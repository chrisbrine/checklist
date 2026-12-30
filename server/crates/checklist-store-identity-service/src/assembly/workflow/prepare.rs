//! `WorkflowPrepare` adapter for `checklist-store-identity-access` (CL-1016).

use super::Preparation;
use checklist_store_core::Error;
use futures_util::future::BoxFuture;
use sqlx::PgConnection;

impl checklist_store_identity_access::owner::WorkflowPrepare for Preparation {
    fn check_role<'a>(
        &'a self,
        db: &'a mut PgConnection,
        role: &'a str,
    ) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(self.check_role(db, role))
    }

    fn prepare<'a>(
        &'a self,
        db: &'a mut PgConnection,
    ) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(self.prepare(db))
    }
}
