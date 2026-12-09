use checklist_object_operations::{
    backend::{Locator, Maintenance},
    versions::{Error, GRANT_SECONDS, Issuer, Objects},
};
use futures_util::{StreamExt, stream};
use sqlx::PgConnection;
use time::OffsetDateTime;
use tokio::time::{Duration, Instant, timeout_at};
use uuid::Uuid;

type Candidate = (Uuid, String, String);

/// Reclaim capacity before command admission so expiry survives a quota refusal.
pub async fn reclaim_upload_quota(
    objects: &Objects,
    project: &str,
    issuer: &Issuer<'_>,
) -> Result<(), Error> {
    let maintenance = objects.maintenance();
    let pool = maintenance.primary();
    let mut read = pool.begin().await?;
    issuer.lock(&mut read, project).await?;
    let cutoff: OffsetDateTime = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&mut *read)
        .await?;
    let candidates = eligible(&mut read, project, cutoff, None).await?;
    read.commit().await?;

    let absent = missing_staging(maintenance, candidates).await;
    if absent.is_empty() {
        return Ok(());
    }
    let mut write = pool.begin().await?;
    issuer.lock(&mut write, project).await?;
    expire(&mut write, project, cutoff, &absent).await?;
    write.commit().await?;
    Ok(())
}

async fn eligible(
    db: &mut PgConnection,
    project: &str,
    cutoff: OffsetDateTime,
    uploads: Option<&[Uuid]>,
) -> Result<Vec<Candidate>, Error> {
    Ok(sqlx::query_as(include_str!("quota_candidates.sql"))
        .bind(project)
        .bind(cutoff)
        .bind(uploads)
        .bind(GRANT_SECONDS as f64)
        .fetch_all(db)
        .await?)
}

async fn missing_staging(maintenance: &Maintenance, candidates: Vec<Candidate>) -> Vec<Uuid> {
    let deadline = Instant::now() + Duration::from_secs(2);
    stream::iter(candidates)
        .map(|(upload, bucket, key)| async move {
            let locator = Locator::new(&bucket, &key).ok()?;
            if locator.staging_upload() != Some(upload) {
                return None;
            }
            matches!(
                timeout_at(deadline, maintenance.present(&locator, false)).await,
                Ok(Ok(false))
            )
            .then_some(upload)
        })
        .buffer_unordered(8)
        .filter_map(std::future::ready)
        .collect()
        .await
}

async fn expire(
    db: &mut PgConnection,
    project: &str,
    cutoff: OffsetDateTime,
    absent: &[Uuid],
) -> Result<(), Error> {
    // Reissue, PUT admission and commit admission all lock the object. Reread
    // after locking, using the original cutoff to reject any intervening grant.
    let locked: Vec<Uuid> = sqlx::query_scalar(
        "SELECT u.id FROM checklist.uploads u JOIN checklist.objects o ON o.id=u.object_id
         WHERE o.project_id=$1 AND u.id=ANY($2) ORDER BY o.id FOR UPDATE OF o SKIP LOCKED",
    )
    .bind(project)
    .bind(absent)
    .fetch_all(&mut *db)
    .await?;
    let expired: Vec<Uuid> = eligible(db, project, cutoff, Some(&locked))
        .await?
        .into_iter()
        .map(|(upload, _, _)| upload)
        .collect();
    sqlx::query(
        "WITH expired AS (
             UPDATE checklist.uploads SET state='expired',revision=revision+1
             WHERE id=ANY($1) RETURNING object_id
         )
         UPDATE checklist.objects SET state='expired',revision=revision+1,updated_at=clock_timestamp()
         WHERE id IN (SELECT object_id FROM expired)",
    )
    .bind(&expired)
    .execute(db)
    .await?;
    Ok(())
}
