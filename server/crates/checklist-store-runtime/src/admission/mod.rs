//! Command and operation admission through the compatibility Store API.

pub use checklist_store_admission::proof::AdmissionKey;
pub use checklist_store_admission::{
    Access, Admission, Authorize, Caller, Command, CommandDigest, CommandId, CommandOutcome,
    Interruption, IssuerKind, Operation, OperationRun, OperationState, Receipt, ReceiptBody,
    ReceiptOutcome, RemovalScope, Scope, Terminal, TransactionWork,
};

use crate::{Error, Store, queues::Lease};
use sqlx::PgConnection;
use uuid::Uuid;

impl Store {
    pub async fn mint_command(
        &self,
        caller: Caller<'_>,
        policy: &impl Authorize,
    ) -> Result<Admission, Error> {
        self.admission.mint_command(caller, policy).await
    }

    pub async fn submit<F>(
        &self,
        command: &Command<'_>,
        policy: &impl Authorize,
        apply: F,
    ) -> Result<Receipt, Error>
    where
        F: for<'db> AsyncFnMut(
            &'db mut PgConnection,
        ) -> Result<TransactionWork<CommandOutcome>, Error>,
    {
        self.admission.submit(command, policy, apply).await
    }

    pub async fn command_status(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        raw_id: &str,
        policy: &impl Authorize,
    ) -> Result<Receipt, Error> {
        self.admission
            .command_status(caller, scope, raw_id, policy)
            .await
    }

    /// End each media round deletion whose worker job has failed for good.
    pub async fn settle_failed_deletions(&self) -> Result<usize, Error> {
        self.admission
            .settle_failed_operations("media_round_delete")
            .await
    }

    pub async fn expire_receipts(&self, limit: u16) -> Result<u64, Error> {
        self.admission.expire_receipts(limit).await
    }

    pub async fn finish_operation<F>(
        &self,
        actor: (Caller<'_>, Scope<'_>),
        run: &OperationRun,
        lease: &Lease,
        policy: &impl Authorize,
        apply: F,
    ) -> Result<(), Error>
    where
        F: for<'db> AsyncFnOnce(&'db mut PgConnection) -> Result<TransactionWork<Terminal>, Error>,
    {
        self.admission
            .finish_operation(actor, run, lease, policy, apply)
            .await
    }

    pub async fn restart_http_operations(&self) -> Result<(), Error> {
        self.admission.restart_http_operations().await
    }

    pub async fn operation_get(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        id: Uuid,
        policy: &impl Authorize,
    ) -> Result<Operation, Error> {
        self.admission
            .operation_get(caller, scope, id, policy)
            .await
    }

    pub async fn start_operation(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        id: Uuid,
        lease: &Lease,
        policy: &impl Authorize,
    ) -> Result<OperationRun, Error> {
        self.admission
            .start_operation(caller, scope, id, lease, policy)
            .await
    }

    pub(crate) async fn start_resumable_operation(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        id: Uuid,
        lease: &Lease,
        policy: &impl Authorize,
    ) -> Result<OperationRun, Error> {
        self.admission
            .start_resumable_operation(caller, scope, id, lease, policy)
            .await
    }
}
