use super::PresealCursor;
use crate::Res;
use checklist_object_operations::StorageError as Error;
use sqlx::{Postgres, pool::PoolConnection, postgres::PgAdvisoryLockGuard};
use std::{future::Future, sync::Arc};
use tokio::{
    runtime::Handle,
    sync::{MappedMutexGuard, Mutex, MutexGuard, OwnedMutexGuard, oneshot, watch},
    time::{Instant, timeout_at},
};

pub struct CaptureLease {
    db: Mutex<Option<PgAdvisoryLockGuard<PoolConnection<Postgres>>>>,
    local: Option<OwnedMutexGuard<PresealCursor>>,
    released: watch::Sender<bool>,
    runtime: Handle,
}

pub type CaptureEffect = Arc<CaptureLease>;

impl CaptureLease {
    pub fn new(
        guard: PgAdvisoryLockGuard<PoolConnection<Postgres>>,
        local: OwnedMutexGuard<PresealCursor>,
    ) -> CaptureEffect {
        let (released, _) = watch::channel(false);
        Arc::new(Self {
            db: Mutex::new(Some(guard)),
            local: Some(local),
            released,
            runtime: Handle::current(),
        })
    }

    pub async fn lock_db(
        &self,
    ) -> Res<MappedMutexGuard<'_, PgAdvisoryLockGuard<PoolConnection<Postgres>>>> {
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

/// Acquire an exclusive PG advisory lock within `deadline`; if the deadline fires
/// while acquisition finishes in flight, release the acquired lock explicitly.
pub async fn acquire_effect_within(
    acquire: impl Future<Output = Res<PgAdvisoryLockGuard<PoolConnection<Postgres>>>> + Send + 'static,
    deadline: Instant,
    on_timeout: Error,
) -> Res<PgAdvisoryLockGuard<PoolConnection<Postgres>>> {
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        let res = acquire.await;
        if let Err(Ok(guard)) = tx.send(res) {
            let _ = guard.release_now().await;
        }
    });
    match timeout_at(deadline, rx).await {
        Ok(Ok(res)) => res,
        Ok(Err(_)) => Err(Error::Unproved),
        Err(_) => Err(on_timeout),
    }
}

/// Release the PG advisory lock before returning; `tokio::spawn` keeps unlock cancel-safe.
pub async fn release_effect(guard: PgAdvisoryLockGuard<PoolConnection<Postgres>>) {
    let _ = tokio::spawn(async move { guard.release_now().await }).await;
}

/// Drop this handle and wait for the last lease owner to finish explicit PG unlock.
pub async fn release_capture(effect: CaptureEffect) {
    let mut released = effect.released.subscribe();
    drop(effect);
    let _ = released.wait_for(|&done| done).await;
}
