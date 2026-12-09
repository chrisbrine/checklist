use super::{Error, Request};
use crate::backend::BucketNames;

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
// Database lock ABI shared with checklist-store::base::ADMISSION_LOCK. The
// store takes it exclusively before moving installation/incarnation fences.
const INSTALLATION_LOCK: i64 = 0x434c_4144_4d49_5401;
const CAPACITY_LOCK: i64 = 0x434c_5452_414e_5346;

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
    pub async fn connect(
        database: &str,
        server_id: Uuid,
        incarnation: Uuid,
        ca: Option<&[u8]>,
    ) -> Result<Self, Error> {
        let mut config = PgConnectOptions::from_str(database)
            .map_err(|_| Error::Unavailable)?
            .disable_statement_logging()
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
        let pool = PgPoolOptions::new()
            .max_connections(2)
            .min_connections(2)
            .test_before_acquire(false)
            .acquire_timeout(Duration::from_secs(2))
            .connect_with(config)
            .await
            .map_err(|_| Error::Unavailable)?;
        let authority = Self {
            pool,
            server_id,
            incarnation,
            admission_lane: Semaphore::new(1),
            lifetime: DEADLINE,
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
        self.pool
            .begin_with("BEGIN READ WRITE")
            .await
            .map_err(Into::into)
    }

    async fn installation(&self, tx: &mut Transaction<'_, Postgres>) -> Result<i64, Error> {
        sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
            .bind(INSTALLATION_LOCK)
            .execute(&mut **tx)
            .await?;
        // Event publication updates the singleton row. The advisory lock already
        // fences installation changes, so the reader takes no heavyweight row lock.
        sqlx::query_scalar(
            "SELECT authority_epoch::bigint FROM checklist.installation
             WHERE singleton AND server_id=$1 AND incarnation=$2 AND admission_mode='writable'
               AND NOT pg_is_in_recovery()
               AND NOT EXISTS (SELECT 1 FROM checklist.promotion_boundary WHERE promoted_at IS NULL)",
        )
        .bind(self.server_id)
        .bind(self.incarnation)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(Error::Forbidden)
    }

    pub(super) async fn admit(
        &self,
        req: &Request,
        buckets: &BucketNames,
    ) -> Result<Admission, Error> {
        // A single local admission operation can use the capacity lock or a connection. Already
        // admitted streams share the other connection and never wait behind an admission queue.
        let _permit = self
            .admission_lane
            .try_acquire()
            .map_err(|_| Error::Capacity)?;
        let mut tx = self
            .pool
            .try_begin_with("BEGIN READ WRITE")
            .await?
            .ok_or(Error::Capacity)?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(CAPACITY_LOCK)
            .execute(&mut *tx)
            .await?;
        let epoch = self.installation(&mut tx).await?;
        let grant = lock_grant(&mut tx, req.id, epoch, self.incarnation).await?;
        if !grant.matches(req, buckets) {
            return Err(Error::Forbidden);
        }
        let started = Instant::now();
        let (now, expires): (OffsetDateTime, OffsetDateTime) = sqlx::query_as(
            "SELECT clock_timestamp(), expires_at FROM checklist.transfer_grants WHERE id=$1",
        )
        .bind(req.id)
        .fetch_one(&mut *tx)
        .await?;
        if expires <= now {
            return Err(Error::Forbidden);
        }
        let deadline = now + self.lifetime;
        grant.check_reservation(&mut tx, deadline).await?;
        check_capacity(&mut tx, now, &grant).await?;
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO checklist.transfer_admissions(id,grant_id,started_at,deadline) VALUES ($1,$2,$3,$4)")
            .bind(id).bind(req.id).bind(now).bind(deadline).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(Admission {
            id,
            grant,
            deadline: started + self.lifetime,
        })
    }

    /// The callback is synchronous. Its caller may hand off one bounded chunk with a
    /// nonblocking write. It cannot await transport readiness while the fence is held.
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
        sqlx::query(
            "WITH ended AS (SELECT clock_timestamp() AS at)
             UPDATE checklist.transfer_admissions
             SET edge_ended_at=ended.at, proxy_ended_at=ended.at, finished_at=ended.at
             FROM ended WHERE id=$1 AND grant_id=$2 AND finished_at IS NULL",
        )
        .bind(admission.id)
        .bind(admission.grant.id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

async fn check_capacity(
    tx: &mut Transaction<'_, Postgres>,
    now: OffsetDateTime,
    grant: &Grant,
) -> Result<(), Error> {
    let (all, issuer): (i64, i64) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE g.issuer_id=$2)
             FROM checklist.transfer_admissions a JOIN checklist.transfer_grants g ON g.id=a.grant_id
             WHERE a.finished_at IS NULL AND a.deadline > $1",
    )
    .bind(now)
    .bind(&grant.issuer)
    .fetch_one(&mut **tx)
    .await?;
    if all >= GLOBAL_LIMIT as i64 || issuer >= ISSUER_LIMIT as i64 {
        return Err(Error::Capacity);
    }
    if let Some(upload) = grant.upload {
        let used: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM checklist.transfer_admissions a
                 JOIN checklist.transfer_grants g ON g.id=a.grant_id WHERE g.upload_id=$1)",
        )
        .bind(upload)
        .fetch_one(&mut **tx)
        .await?;
        if used {
            return Err(Error::Forbidden);
        }
    }
    Ok(())
}
