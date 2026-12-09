use checklist_object_operations::{
    backend::{Locator, Maintenance},
    uploads::lock_quota,
    versions::{Error, GRANT_SECONDS, Issuer, Objects, lock_ticket},
};
use futures_util::{StreamExt, stream};
use sqlx::PgConnection;
use time::OffsetDateTime;
use tokio::time::{Duration, Instant, timeout_at};
use uuid::Uuid;

type Candidate = (Uuid, String, String);

#[derive(Clone)]
pub struct UploadQuotaCleanup {
    cutoff: OffsetDateTime,
    absent: Vec<Uuid>,
}

impl UploadQuotaCleanup {
    /// Observe staging without holding database locks during storage I/O.
    pub async fn inspect(
        objects: &Objects,
        project: &str,
        issuer: &Issuer<'_>,
    ) -> Result<Option<Self>, Error> {
        let maintenance = objects.maintenance();
        let mut read = maintenance.primary().begin().await?;
        issuer.lock(&mut read, project).await?;
        let cutoff = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&mut *read)
            .await?;
        let candidates = eligible(&mut read, project, cutoff, None).await?;
        read.commit().await?;

        let absent = missing_staging(maintenance, candidates).await;
        Ok((!absent.is_empty()).then_some(Self { cutoff, absent }))
    }

    /// Apply only in the authorized reservation transaction.
    pub async fn reclaim(
        &self,
        db: &mut PgConnection,
        project: &str,
        issuer: &Issuer<'_>,
        ticket: Option<&str>,
    ) -> Result<bool, Error> {
        issuer.lock(db, project).await?;
        lock_ticket(db, project, ticket).await?;
        lock_quota(db, project).await?;
        expire(db, project, self.cutoff, &self.absent).await
    }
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
) -> Result<bool, Error> {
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
    let result = sqlx::query(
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
    Ok(result.rows_affected() != 0)
}
