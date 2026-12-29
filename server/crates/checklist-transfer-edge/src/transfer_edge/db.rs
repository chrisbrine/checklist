use super::{Error, Request};
use crate::backend::BucketNames;

mod admission;
mod grant;

pub(super) use grant::Grant;
use grant::lock_grant;
use sqlx::{
    ConnectOptions, PgPool, Postgres, Transaction,
    postgres::{PgConnectOptions, PgPoolOptions, PgSslMode},
};
use std::{net::IpAddr, str::FromStr, time::Duration};
use time::OffsetDateTime;
use tokio::{sync::Semaphore, time::Instant};
use uuid::Uuid;

pub const GLOBAL_LIMIT: u32 = 32;
pub const ISSUER_LIMIT: u32 = 2;
pub const DEADLINE: Duration = Duration::from_secs(15 * 60);
// Matches checklist_store_core::postgres::STATEMENT_CACHE_CAPACITY (edge has no store-core dep).
const STATEMENT_CACHE_CAPACITY: usize = 1024;
// Database lock ABI shared with checklist-store::base::ADMISSION_LOCK. The
// store takes it exclusively before moving installation/incarnation fences.
const INSTALLATION_LOCK: i64 = 0x434c_4144_4d49_5401;

fn connect_options(database: &str, ca: Option<&[u8]>) -> Result<PgConnectOptions, Error> {
    let mut config = PgConnectOptions::from_str(database)
        .map_err(|_| Error::Unavailable)?
        .disable_statement_logging()
        .statement_cache_capacity(STATEMENT_CACHE_CAPACITY)
        .options([("statement_timeout", "1500ms")]);
    let loopback = config
        .get_host()
        .parse::<IpAddr>()
        .is_ok_and(|ip| ip.is_loopback());
    if !loopback && config.get_socket().is_none() {
        config = config.ssl_mode(PgSslMode::VerifyFull);
    }
    if let Some(ca) = ca {
        config = config.ssl_root_cert_from_pem(ca.to_vec());
    }
    Ok(config)
}

pub struct Authority {
    pool: PgPool,
    server_id: Uuid,
    incarnation: Uuid,
    admission_lane: Semaphore,
    lifetime: Duration,
}

pub(super) struct Admission {
    pub(super) id: Uuid,
    pub(super) grant: Grant,
    pub(super) deadline: Instant,
}

impl Authority {
    pub async fn connect(database: &str, server_id: Uuid, incarnation: Uuid, ca: Option<&[u8]>) -> Result<Self, Error> {
        let config = connect_options(database, ca)?;
        let pool = PgPoolOptions::new()
            .max_connections(2).min_connections(2).test_before_acquire(false)
            .acquire_timeout(Duration::from_secs(2)).connect_with(config).await
            .map_err(|_| Error::Unavailable)?;
        let authority = Self {
            pool, server_id, incarnation, admission_lane: Semaphore::new(1), lifetime: DEADLINE,
        };
        let mut tx = authority.begin().await?;
        authority.installation(&mut tx).await?;
        tx.rollback().await?;
        Ok(authority)
    }

    /// Exercise the same primary-enforced deadline with a shorter fixture duration.
    #[cfg(any(all(test, target_os = "linux"), feature = "difftest-fixture"))]
    pub fn shorten_deadline(&mut self, lifetime: Duration) -> Result<(), Error> {
        if lifetime.is_zero() || lifetime > DEADLINE {
            return Err(Error::Unavailable);
        }
        self.lifetime = lifetime;
        Ok(())
    }

    async fn begin(&self) -> Result<Transaction<'static, Postgres>, Error> {
        self.pool.begin_with("BEGIN READ WRITE").await.map_err(Into::into)
    }
    async fn installation(&self, tx: &mut Transaction<'_, Postgres>) -> Result<i64, Error> {
        sqlx::query("SELECT pg_advisory_xact_lock_shared($1)").bind(INSTALLATION_LOCK).execute(&mut **tx).await?;
        // Event publication updates the singleton row. The advisory lock already
        // fences installation changes, so the reader takes no heavyweight row lock.
        sqlx::query_scalar(
            "SELECT authority_epoch::bigint FROM checklist.installation
             WHERE singleton AND server_id=$1 AND incarnation=$2 AND admission_mode='writable'
               AND NOT pg_is_in_recovery()
               AND NOT EXISTS (SELECT 1 FROM checklist.promotion_boundary WHERE promoted_at IS NULL)",
        )
        .bind(self.server_id).bind(self.incarnation).fetch_optional(&mut **tx).await?
        .ok_or(Error::Forbidden)
    }

    /// The callback is synchronous. It may make bounded, nonblocking handoffs.
    /// It cannot await transport readiness while the fence is held.
    pub(super) async fn recheck<T>(
        &self,
        admission: &Admission,
        handoff: impl FnOnce() -> Result<T, Error>,
    ) -> Result<T, Error> {
        // The transport's absolute deadline also covers pool wait, lock wait and commit.
        let mut tx = self.begin().await?;
        if admission.grant.put {
            admission
                .grant
                .lock_upload(&mut tx, self.server_id, self.incarnation, admission.id)
                .await?;
        } else {
            self.lock_read(&mut tx, admission).await?;
        }
        if Instant::now() >= admission.deadline {
            return Err(Error::Deadline);
        }
        let result = handoff();
        // A commit error stops the transfer. It cannot release a pending capacity charge.
        tx.commit().await?;
        result
    }

    async fn lock_read(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        admission: &Admission,
    ) -> Result<(), Error> {
        let epoch = self.installation(tx).await?;
        let current = lock_grant(tx, admission.grant.id, epoch, self.incarnation).await?;
        if !current.same_transfer(&admission.grant) {
            return Err(Error::Forbidden);
        }
        let deadline = sqlx::query_scalar::<_, OffsetDateTime>(
            "SELECT deadline FROM checklist.transfer_admissions
             WHERE id=$1 AND grant_id=$2 AND finished_at IS NULL
               AND edge_ended_at IS NULL AND proxy_ended_at IS NULL AND deadline > clock_timestamp()
             FOR SHARE",
        )
        .bind(admission.id)
        .bind(admission.grant.id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(Error::Forbidden)?;
        current.check_reservation(tx, deadline).await
    }

    pub(super) async fn end(&self, admission: &Admission) -> Result<(), Error> {
        // Called only after both owned transports and their pending buffers have been dropped.
        end_with_retry(self, admission).await
    }

    async fn try_end(&self, admission: &Admission) -> Result<(), sqlx::Error> {
        let mut tx = self.pool.begin_with("BEGIN READ WRITE").await?;
        sqlx::query("SET LOCAL lock_timeout = '1250ms'").execute(&mut *tx).await?;
        let res = sqlx::query(
            "WITH ended AS (SELECT clock_timestamp() AS at)
             UPDATE checklist.transfer_admissions
             SET edge_ended_at=ended.at, proxy_ended_at=ended.at, finished_at=ended.at
             FROM ended WHERE id=$1 AND grant_id=$2 AND finished_at IS NULL",
        )
        .bind(admission.id).bind(admission.grant.id).execute(&mut *tx).await;
        if let Err(err) = res {
            // Release the 2-connection edge pool slot before any retry backoff sleep.
            let _ = tx.rollback().await;
            return Err(err);
        }
        tx.commit().await
    }
}

async fn end_with_retry(authority: &Authority, admission: &Admission) -> Result<(), Error> {
    for delay in [Some(50), Some(150), None] {
        let Err(err) = authority.try_end(admission).await else { return Ok(()); };
        let (true, Some(ms)) = (retryable_end(&err), delay) else { return Err(Error::Unavailable); };
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }
    Err(Error::Unavailable)
}

fn retryable_end(err: &sqlx::Error) -> bool {
    let code = err.as_database_error().and_then(|e| e.code());
    matches!(code.as_deref(), Some("55P03" | "40001" | "40P01" | "57014"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_connect_options_set_statement_cache_capacity_to_1024() {
        let options = connect_options("postgres://postgres@127.0.0.1:5432/checklist", None).unwrap();
        let debug = format!("{options:?}");
        assert!(debug.contains("statement_cache_capacity: 1024"), "unexpected edge connect options: {debug}");
    }
}
