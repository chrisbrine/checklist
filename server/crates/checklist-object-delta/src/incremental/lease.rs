use super::PresealCursor;
use crate::Res;
use checklist_object_operations::StorageError as Error;
use sqlx::{PgConnection, Postgres, pool::PoolConnection, postgres::PgAdvisoryLockGuard};
use std::{future::Future, sync::Arc};
use tokio::{
    runtime::Handle,
    sync::{MappedMutexGuard, Mutex, MutexGuard, OwnedMutexGuard, oneshot, watch},
    time::{Instant, timeout_at},
};

type EffectGuard = PgAdvisoryLockGuard<PoolConnection<Postgres>>;

/// Guard holding a PG advisory lock that always releases explicitly:
/// awaited via `release()`, or spawned on `runtime` if dropped early
/// (for example when `renew_during` cancels `Captures::retire`).
pub struct ExplicitEffect {
    guard: Option<EffectGuard>,
    runtime: Handle,
}

impl ExplicitEffect {
    pub fn new(guard: EffectGuard) -> Self {
        Self {
            guard: Some(guard),
            runtime: Handle::current(),
        }
    }

    pub fn conn_mut(&mut self) -> Res<&mut PgConnection> {
        self.guard.as_deref_mut().ok_or(Error::Unproved)
    }

    pub async fn release(mut self) {
        if let Some(guard) = self.guard.take() {
            release_effect(guard).await;
        }
    }
}

fn spawn_release(runtime: &Handle, guard: EffectGuard) {
    drop(runtime.spawn(async move {
        let _ = guard.release_now().await;
    }));
}

impl Drop for ExplicitEffect {
    fn drop(&mut self) {
        if let Some(guard) = self.guard.take() {
            spawn_release(&self.runtime, guard);
        }
    }
}

pub struct CaptureLease {
    db: Mutex<Option<EffectGuard>>,
    local: Option<OwnedMutexGuard<PresealCursor>>,
    released: watch::Sender<bool>,
    runtime: Handle,
}

pub type CaptureEffect = Arc<CaptureLease>;

impl CaptureLease {
    pub fn new(guard: EffectGuard, local: OwnedMutexGuard<PresealCursor>) -> CaptureEffect {
        let (released, _) = watch::channel(false);
        Arc::new(Self {
            db: Mutex::new(Some(guard)),
            local: Some(local),
            released,
            runtime: Handle::current(),
        })
    }

    pub async fn lock_db(&self) -> Res<MappedMutexGuard<'_, EffectGuard>> {
        MutexGuard::try_map(self.db.lock().await, Option::as_mut).map_err(|_| Error::Unproved)
    }
}

impl Drop for CaptureLease {
    fn drop(&mut self) {
        let Some(guard) = self.db.get_mut().take() else {
            let _ = self.released.send(true);
            return;
        };
        let local = self.local.take();
        let released = self.released.clone();
        drop(self.runtime.spawn(async move {
            let _ = guard.release_now().await;
            drop(local);
            let _ = released.send(true);
        }));
    }
}

pub async fn within<T>(deadline: Instant, fut: impl Future<Output = Res<T>>) -> Res<T> {
    timeout_at(deadline, fut)
        .await
        .map_err(|_| Error::CaptureDeadline)?
}

struct PendingAcquire {
    rx: oneshot::Receiver<Res<EffectGuard>>,
    runtime: Handle,
}

impl PendingAcquire {
    fn new(rx: oneshot::Receiver<Res<EffectGuard>>) -> Self {
        Self {
            rx,
            runtime: Handle::current(),
        }
    }

    async fn drain_explicit(&mut self) {
        self.rx.close();
        if let Ok(Ok(guard)) = self.rx.try_recv() {
            release_effect(guard).await;
        }
    }
}

impl Drop for PendingAcquire {
    fn drop(&mut self) {
        self.rx.close();
        if let Ok(Ok(guard)) = self.rx.try_recv() {
            spawn_release(&self.runtime, guard);
        }
    }
}

/// Acquire an exclusive PG advisory lock within `deadline`; if the deadline fires
/// while acquisition finishes in flight (or right as the result arrives), release
/// the acquired lock explicitly instead of falling back to delayed Drop unlock.
pub async fn acquire_effect_within(
    acquire: impl Future<Output = Res<EffectGuard>> + Send + 'static,
    deadline: Instant,
    on_timeout: Error,
) -> Res<EffectGuard> {
    let (tx, rx) = oneshot::channel();
    let mut pending = PendingAcquire::new(rx);
    tokio::spawn(async move {
        let res = acquire.await;
        if let Err(Ok(guard)) = tx.send(res) {
            let _ = guard.release_now().await;
        }
    });
    match timeout_at(deadline, &mut pending.rx).await {
        Ok(Ok(res)) => res,
        Ok(Err(_)) => Err(Error::Unproved),
        Err(_) => {
            pending.drain_explicit().await;
            Err(on_timeout)
        }
    }
}

/// Release the PG advisory lock before returning; `tokio::spawn` keeps unlock cancel-safe.
pub async fn release_effect(guard: EffectGuard) {
    let _ = tokio::spawn(async move { guard.release_now().await }).await;
}

/// Drop this handle and wait for the last lease owner to finish explicit PG unlock.
pub async fn release_capture(effect: CaptureEffect) {
    let mut released = effect.released.subscribe();
    drop(effect);
    let _ = released.wait_for(|&done| done).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::{
        PgPool,
        postgres::{PgAdvisoryLock, PgPoolOptions},
    };
    use std::{
        sync::atomic::{AtomicBool, Ordering},
        time::Duration,
    };
    use tokio::sync::Notify;
    use uuid::Uuid;

    async fn check_before_return(
        armed: Arc<AtomicBool>,
        unlocked: Arc<AtomicBool>,
        done: Arc<Notify>,
        probe_pool: PgPool,
        key: String,
    ) -> Result<bool, sqlx::Error> {
        if !armed.swap(false, Ordering::SeqCst) {
            return Ok(true);
        }
        let mut conn = probe_pool.acquire().await.unwrap();
        if let sqlx::Either::Left(g) = PgAdvisoryLock::new(key)
            .try_acquire(&mut *conn)
            .await
            .unwrap()
        {
            let _ = g.release_now().await;
            unlocked.store(true, Ordering::SeqCst);
        }
        done.notify_one();
        Ok(true)
    }

    async fn lock_on(pool: &PgPool, lock: &PgAdvisoryLock) -> EffectGuard {
        lock.try_acquire(pool.acquire().await.unwrap())
            .await
            .unwrap()
            .left()
            .unwrap()
    }

    async fn open_probed_pools(
        dsn: &str,
        key: String,
    ) -> (
        PgPool,
        PgPool,
        Arc<AtomicBool>,
        Arc<AtomicBool>,
        Arc<Notify>,
    ) {
        let pool_b = PgPoolOptions::new()
            .max_connections(2)
            .connect(dsn)
            .await
            .unwrap();
        let (armed, unlocked, returned) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
            Arc::new(Notify::new()),
        );
        let (a_arm, a_ok, a_done, p_b) = (
            armed.clone(),
            unlocked.clone(),
            returned.clone(),
            pool_b.clone(),
        );
        let pool_a = PgPoolOptions::new()
            .max_connections(2)
            .after_release(move |_, _| {
                Box::pin(check_before_return(
                    a_arm.clone(),
                    a_ok.clone(),
                    a_done.clone(),
                    p_b.clone(),
                    key.clone(),
                ))
            })
            .connect(dsn)
            .await
            .unwrap();
        (pool_a, pool_b, armed, unlocked, returned)
    }

    async fn run_pending_acquire_test() {
        let Ok(dsn) = std::env::var("CHECKLIST_TEST_DATABASE_URL") else {
            return;
        };
        let key = format!("checklist.retention.effect:{}", Uuid::new_v4());
        let (pool_a, pool_b, armed, unlocked, returned) =
            open_probed_pools(&dsn, key.clone()).await;
        let lock = PgAdvisoryLock::new(key);

        let guard = lock_on(&pool_a, &lock).await;
        let (tx, rx) = oneshot::channel();
        let mut pending = PendingAcquire::new(rx);
        tx.send(Ok(guard)).ok().unwrap();
        armed.store(true, Ordering::SeqCst);
        pending.drain_explicit().await;
        tokio::time::timeout(Duration::from_secs(2), returned.notified())
            .await
            .unwrap();
        assert!(
            unlocked.swap(false, Ordering::SeqCst),
            "drain_explicit must unlock before pool return"
        );

        let guard = lock_on(&pool_a, &lock).await;
        let (tx, rx) = oneshot::channel();
        let pending = PendingAcquire::new(rx);
        tx.send(Ok(guard)).ok().unwrap();
        armed.store(true, Ordering::SeqCst);
        drop(pending);
        tokio::time::timeout(Duration::from_secs(2), returned.notified())
            .await
            .unwrap();
        assert!(
            unlocked.load(Ordering::SeqCst),
            "PendingAcquire::drop must unlock before pool return"
        );

        pool_a.close().await;
        pool_b.close().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn pending_acquire_drains_pre_sent_guard_explicitly_on_timeout_and_drop() {
        run_pending_acquire_test().await;
    }
}
