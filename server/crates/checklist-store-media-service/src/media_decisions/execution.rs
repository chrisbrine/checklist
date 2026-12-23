//! The queued operations of the media decisions, for the worker that runs them.

#[cfg(feature = "difftest-fixture")]
use super::scans::ReceiptScans;
use super::{DecisionContext, DeletionProgress, DeletionRun, MediaDecisions, PreparedDeletion};
use checklist_store_admission::{Authorize, Caller, OperationRun, Scope, queues::Lease};
use checklist_store_core::Error;

impl MediaDecisions {
    /// Spend at most `slice` on the receipt search of one deletion turn.
    #[cfg(feature = "difftest-fixture")]
    pub fn with_scan_slice(mut self, slice: std::time::Duration) -> Self {
        self.scans = std::sync::Arc::new(ReceiptScans::with_slice(slice));
        self
    }

    /// Prepare against a fixed snapshot after the common runner starts the operation.
    pub async fn prepare_deletion(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        run: &OperationRun,
    ) -> Result<PreparedDeletion, Error> {
        self.execution_context()
            .prepare_deletion(caller, scope, run)
            .await
    }
    pub async fn advance_deletion(
        &self,
        request: DeletionRun<'_, impl Authorize>,
        prepared: &mut PreparedDeletion,
    ) -> Result<DeletionProgress, Error> {
        self.execution_context()
            .advance_deletion(request, prepared)
            .await
    }
    pub async fn finish_successor(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        run: &OperationRun,
        lease: &Lease,
        policy: &impl Authorize,
    ) -> Result<(), Error> {
        self.execution_context()
            .finish_successor(DeletionRun {
                caller,
                scope,
                run,
                lease,
                policy,
            })
            .await
    }
    fn execution_context(&self) -> DecisionContext<'_> {
        DecisionContext {
            primary: &self.primary,
            admission: &self.admission,
            key: &self.key,
            key_version: self.key_version,
            scans: &self.scans,
        }
    }
}
