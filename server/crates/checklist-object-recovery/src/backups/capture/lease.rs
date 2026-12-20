use super::{CAPTURE_PER_BODY, CAPTURE_TIMEOUT, Error, MAX_CAPTURE_OBJECTS, Res, unproved};
use checklist_object_delta::incremental::PresealCursor;
use sqlx::{Postgres, pool::PoolConnection, postgres::PgAdvisoryLockGuard};
use std::{future::Future, sync::Arc, time::Duration};
use tokio::{
    sync::{Mutex, OwnedMutexGuard},
    time::{Instant, timeout_at},
};

pub(super) struct CaptureLease {
    pub(super) db: Mutex<PgAdvisoryLockGuard<PoolConnection<Postgres>>>,
    pub(super) _local: OwnedMutexGuard<PresealCursor>,
}
pub(super) type CaptureEffect = Arc<CaptureLease>;
pub(super) fn materialization_timeout(objects: i64) -> Res<Duration> {
    let count = u32::try_from(objects).map_err(unproved)?;
    if objects > MAX_CAPTURE_OBJECTS {
        return Err(Error::CaptureObjectCapacity);
    }
    Ok(CAPTURE_TIMEOUT + CAPTURE_PER_BODY * count)
}
pub(super) async fn within<T>(deadline: Instant, fut: impl Future<Output = Res<T>>) -> Res<T> {
    timeout_at(deadline, fut)
        .await
        .map_err(|_| Error::CaptureDeadline)?
}
/// Release the PG advisory lock before returning; `tokio::spawn` keeps unlock cancel-safe.
pub(super) async fn release_effect(guard: PgAdvisoryLockGuard<PoolConnection<Postgres>>) {
    let _ = tokio::spawn(async move { guard.release_now().await }).await;
}
pub(super) async fn release_capture(effect: CaptureEffect) {
    if let Ok(CaptureLease { db, _local }) = Arc::try_unwrap(effect) {
        release_effect(db.into_inner()).await;
        drop(_local);
    }
}
