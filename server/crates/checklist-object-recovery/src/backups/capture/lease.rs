#[cfg(test)]
use super::CAPTURE_TIMEOUT;
use super::{CAPTURE_PER_BODY, Error, MAX_CAPTURE_OBJECTS, Res, exclusive_effect, unproved};
pub(super) use checklist_object_delta::incremental::{
    CaptureEffect, CaptureLease, ExplicitEffect, release_capture, release_effect, within,
};
use sqlx::{PgPool, Postgres, pool::PoolConnection, postgres::PgAdvisoryLockGuard};
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

pub(super) fn materialization_timeout_from(base: Duration, objects: i64) -> Res<Duration> {
    let count = u32::try_from(objects).map_err(unproved)?;
    if objects > MAX_CAPTURE_OBJECTS {
        return Err(Error::CaptureObjectCapacity);
    }
    Ok(base + CAPTURE_PER_BODY * count)
}

#[cfg(test)]
pub(super) fn materialization_timeout(objects: i64) -> Res<Duration> {
    materialization_timeout_from(CAPTURE_TIMEOUT, objects)
}

pub(super) async fn acquire_effect_within(
    primary: &PgPool,
    id: Uuid,
    deadline: Instant,
    on_timeout: Error,
) -> Res<PgAdvisoryLockGuard<PoolConnection<Postgres>>> {
    let pool = primary.clone();
    checklist_object_delta::incremental::acquire_effect_within(
        async move { exclusive_effect(&pool, id).await },
        deadline,
        on_timeout,
    )
    .await
}
