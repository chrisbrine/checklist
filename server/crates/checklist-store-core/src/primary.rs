use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};

use sqlx::{PgPool, Postgres, Transaction};

type BeginFuture<'a> =
    Pin<Box<dyn Future<Output = Result<(Transaction<'static, Postgres>, Installation), Error>> + Send + 'a>>;

use crate::cache::Cache;
use crate::{
    Error, Identity, Installation, Lane, PoolBeginMetrics, begin_exclusive, begin_shared,
    check_identity,
};

/// A pool bound to the primary endpoint verified by the deployment control plane.
pub struct Primary {
    pool: PgPool,
    identity: Identity,
    blocked: AtomicBool,
    cache: Cache,
    pool_begin_metrics: PoolBeginMetrics,
}

impl Primary {
    /// The pool's endpoint must not transparently fail over to another primary.
    pub fn for_verified_primary(pool: PgPool, identity: Identity) -> Self {
        Self {
            pool,
            identity,
            blocked: AtomicBool::new(false),
            cache: Cache::default(),
            pool_begin_metrics: PoolBeginMetrics::default(),
        }
    }

    pub fn identity(&self) -> Identity {
        self.identity
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    pub fn block(&self) {
        self.blocked.store(true, Ordering::Release);
        self.cache.flush();
    }

    pub fn cache(&self) -> &Cache {
        &self.cache
    }

    #[cfg(feature = "difftest-fixture")]
    pub fn is_blocked(&self) -> bool {
        self.blocked.load(Ordering::Acquire)
    }

    /// Called after the recovery transaction has durably updated the incarnation.
    #[cfg(feature = "difftest-fixture")]
    pub fn with_recovered_identity(&self, identity: Identity) -> Self {
        Self::for_verified_primary(self.pool.clone(), identity)
    }

    /// Takes the exclusive maintenance fence and verifies the installed identity.
    /// Recovery commands also use this path while the previous writer is blocked.
    pub fn begin_maintenance(
        &self,
        lane: Option<Lane>,
    ) -> impl Future<Output = Result<(Transaction<'static, Postgres>, Installation), Error>> + Send + '_ {
        let fut: BeginFuture<'_> = Box::pin(self.begin_maintenance_inner(lane));
        fut
    }

    async fn begin_maintenance_inner(
        &self,
        lane: Option<Lane>,
    ) -> Result<(Transaction<'static, Postgres>, Installation), Error> {
        let mut tx = begin_exclusive(&self.pool).await?;
        let installation = check_identity(&mut tx, self.identity, lane).await?;
        Ok((tx, installation))
    }

    pub fn begin(
        &self,
        lane: Lane,
    ) -> impl Future<Output = Result<(Transaction<'static, Postgres>, Installation), Error>> + Send + '_ {
        let fut: BeginFuture<'_> = Box::pin(self.begin_inner(lane));
        fut
    }

    async fn begin_inner(
        &self,
        lane: Lane,
    ) -> Result<(Transaction<'static, Postgres>, Installation), Error> {
        self.require_primary()?;
        let tx = begin_shared(
            &self.pool,
            matches!(lane, Lane::Snapshot),
            &self.pool_begin_metrics,
        )
        .await?;
        self.admit(tx, lane).await
    }

    /// `begin`, or with `wait` false refuse with 55P03 while maintenance holds the fence.
    pub fn begin_with(
        &self,
        lane: Lane,
        wait: bool,
    ) -> impl Future<Output = Result<(Transaction<'static, Postgres>, Installation), Error>> + Send + '_ {
        let fut: BeginFuture<'_> = Box::pin(self.begin_with_inner(lane, wait));
        fut
    }

    async fn begin_with_inner(
        &self,
        lane: Lane,
        wait: bool,
    ) -> Result<(Transaction<'static, Postgres>, Installation), Error> {
        if wait {
            return self.begin(lane).await;
        }
        self.require_primary()?;
        let snapshot = matches!(lane, Lane::Snapshot);
        let tx =
            crate::fence::begin_shared_now(&self.pool, snapshot, &self.pool_begin_metrics).await?;
        self.admit(tx, lane).await
    }

    /// Credential checks and status use one committed snapshot without the
    /// writer admission fence, so they answer while maintenance holds it. The
    /// snapshot stays writable only because token checks take FOR SHARE row
    /// locks; callers write nothing, and every mutation takes the fence again.
    pub fn begin_observation(
        &self,
    ) -> impl Future<Output = Result<(Transaction<'static, Postgres>, Installation), Error>> + Send + '_ {
        let fut: BeginFuture<'_> = Box::pin(self.begin_observation_inner());
        fut
    }

    async fn begin_observation_inner(
        &self,
    ) -> Result<(Transaction<'static, Postgres>, Installation), Error> {
        self.require_primary()?;
        let tx = crate::fence::begin_observation(&self.pool, &self.pool_begin_metrics).await?;
        self.admit(tx, Lane::Snapshot).await
    }

    pub async fn service_diagnostics(&self) -> Result<serde_json::Value, Error> {
        let (mut db, installation) = self.begin_observation().await?;
        let result = self
            .service_diagnostics_in_tx(&mut db, installation.authority_epoch)
            .await?;
        db.commit().await?;
        Ok(result)
    }

    pub async fn service_diagnostics_in_tx(
        &self,
        db: &mut sqlx::PgConnection,
        authority_epoch: i64,
    ) -> Result<serde_json::Value, Error> {
        let active = crate::fence::active_writer_holds(db).await?;
        Ok(serde_json::json!({
            "server_id": self.identity.server_id,
            "incarnation": self.identity.incarnation,
            "authority_epoch": authority_epoch,
            "capabilities": ["command_admissions", "events", "mcp", "owner_reauth"],
            "busy_periods": {"active": active, "recent": []},
            "native_reply_listener": {
                "state": "disabled",
                "claude_relay": "stopped",
                "codex_queue_relay": "off",
                "message": "The Rust service uses authenticated broker routes for native observations."
            }
        }))
    }

    /// Take exclusive admission on the current writable primary.
    #[cfg(feature = "difftest-fixture")]
    pub async fn begin_exclusive_write(
        &self,
    ) -> Result<(Transaction<'static, Postgres>, Installation), Error> {
        self.require_primary()?;
        let tx = begin_exclusive(&self.pool).await?;
        self.admit(tx, Lane::Write).await
    }

    /// Verify the process-local primary latch and database installation identity
    /// on an already-open connection without acquiring a second pool connection.
    pub async fn check_identity(
        &self,
        db: &mut sqlx::PgConnection,
        lane: Lane,
    ) -> Result<Installation, Error> {
        self.require_primary()?;
        let installation = check_identity(db, self.identity, Some(lane)).await;
        if matches!(installation, Err(Error::ContinuityUnproved)) {
            self.block();
        }
        let installation = installation?;
        self.require_primary()?;
        Ok(installation)
    }

    async fn admit(
        &self,
        mut tx: Transaction<'static, Postgres>,
        lane: Lane,
    ) -> Result<(Transaction<'static, Postgres>, Installation), Error> {
        let installation = self.check_identity(&mut tx, lane).await?;
        Ok((tx, installation))
    }

    fn require_primary(&self) -> Result<(), Error> {
        if self.blocked.load(Ordering::Acquire) {
            return Err(Error::Fenced);
        }
        Ok(())
    }

    /// Includes pool checkout, SQL BEGIN round-trip, and shared admission lock wait.
    pub fn pool_begin_metrics(&self) -> (u64, u64, u64) {
        self.pool_begin_metrics.counts()
    }
}
