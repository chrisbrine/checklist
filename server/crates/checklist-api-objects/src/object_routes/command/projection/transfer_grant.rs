use crate::object_routes::{Caller, Failure, Issuer, ObjectCommands};
use axum::http::StatusCode;
use checklist_store_core::Error;
use sqlx::{Postgres, Transaction};
use std::time::Duration;

// Every transfer grant (upload PUT or download GET) inserts into
// transfer_grants, whose statement trigger takes the shared reference fence.
// A retention scan holds that fence FOR UPDATE for up to 5 s per statement.
// Each individual lock wait keeps the ordinary 1.5 s timeout. Only the wait
// for this one row can retry.
const MAX_FENCE_WAITS: usize = 5;
const GRANT_SETUP_BUDGET: Duration = Duration::from_secs(8);

impl ObjectCommands {
    /// Begin a transaction that may sign a transfer grant: queue on the shared
    /// reference fence first, then lock the caller's authority.
    pub(in crate::object_routes) async fn begin_transfer_grant(
        &self,
        caller: &Caller<'_>,
        issuer: &Issuer<'_>,
        project: &str,
    ) -> Result<Transaction<'static, Postgres>, Failure> {
        // Include pool checkout and reauthentication while the fence is held.
        tokio::time::timeout(GRANT_SETUP_BUDGET, async {
            let mut db = wait_for_fence(|| self.try_grant_fence()).await?;
            self.authorize(&mut db, caller, issuer, project).await?;
            Ok(db)
        })
        .await
        .map_err(|_| fence_busy())?
    }

    async fn try_grant_fence(&self) -> Result<Option<Transaction<'static, Postgres>>, Failure> {
        let mut db = self.transaction().await?;
        // The transfer_grants insert takes this shared lock in a trigger.
        // Queue before locking the ticket, object, or caller's grant rows.
        let locked = sqlx::query(
            "SELECT singleton FROM checklist.epic_reference_fence WHERE singleton FOR SHARE",
        )
        .fetch_one(&mut *db)
        .await
        .map_err(Error::from);
        if matches!(&locked, Err(error) if error.sqlstate() == Some("55P03")) {
            db.rollback().await.map_err(Error::from)?;
            return Ok(None);
        }
        locked?;
        Ok(Some(db))
    }
}

async fn wait_for_fence<T, F>(mut acquire: impl FnMut() -> F) -> Result<T, Failure>
where
    F: Future<Output = Result<Option<T>, Failure>>,
{
    for _ in 0..MAX_FENCE_WAITS {
        if let Some(granted) = acquire().await? {
            return Ok(granted);
        }
    }
    Err(fence_busy())
}

fn fence_busy() -> Failure {
    Failure::new(StatusCode::SERVICE_UNAVAILABLE, "OBJECT_WORK_BUSY")
}

#[cfg(test)]
mod tests;
