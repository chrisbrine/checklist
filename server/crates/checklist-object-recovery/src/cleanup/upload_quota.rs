use checklist_object_operations::{
    backend::{Locator, Maintenance},
    uploads::lock_quota,
    versions::{Error, GRANT_SECONDS, Issuer, Objects, lock_ticket, try_lock_series},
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
        .bind(project).bind(cutoff).bind(uploads).bind(GRANT_SECONDS as f64)
        .fetch_all(db).await?)
}

async fn missing_staging(maintenance: &Maintenance, candidates: Vec<Candidate>) -> Vec<Uuid> {
    let deadline = Instant::now() + Duration::from_secs(2);
    stream::iter(candidates)
        .map(|(upload, bucket, key)| async move {
            let locator = Locator::new(&bucket, &key).ok()?;
            if locator.staging_upload() != Some(upload) {
                return None;
            }
            matches!(timeout_at(deadline, maintenance.present(&locator, false)).await, Ok(Ok(false)))
                .then_some(upload)
        })
        .buffer_unordered(8).filter_map(std::future::ready).collect().await
}

async fn lock_candidate_series(
    db: &mut PgConnection,
    project: &str,
    absent: &[Uuid],
) -> Result<Vec<Uuid>, Error> {
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT u.id, o.object_series_id FROM checklist.uploads u JOIN checklist.objects o ON o.id=u.object_id
         WHERE o.project_id=$1 AND u.id=ANY($2) ORDER BY o.object_series_id, o.id",
    ).bind(project).bind(absent).fetch_all(&mut *db).await?;
    let (mut uploads, mut current) = (Vec::with_capacity(rows.len()), None);
    for (upload, series) in rows {
        let ok = match current {
            Some((last, ok)) if last == series => ok,
            _ => {
                let ok = try_lock_series(db, series).await?;
                current = Some((series, ok));
                ok
            }
        };
        if ok {
            uploads.push(upload);
        }
    }
    Ok(uploads)
}

async fn expire(
    db: &mut PgConnection,
    project: &str,
    cutoff: OffsetDateTime,
    absent: &[Uuid],
) -> Result<bool, Error> {
    // Lock each candidate's series before its object row so cleanup matches
    // commit, reissue and reservation lock order and skips busy series.
    let series_locked = lock_candidate_series(db, project, absent).await?;
    if series_locked.is_empty() {
        return Ok(false);
    }
    let locked: Vec<Uuid> = sqlx::query_scalar(
        "SELECT u.id FROM checklist.uploads u JOIN checklist.objects o ON o.id=u.object_id
         WHERE o.project_id=$1 AND u.id=ANY($2) ORDER BY o.object_series_id, o.id FOR UPDATE OF o SKIP LOCKED",
    ).bind(project).bind(&series_locked).fetch_all(&mut *db).await?;
    let expired: Vec<Uuid> = eligible(db, project, cutoff, Some(&locked)).await?.into_iter().map(|(id, _, _)| id).collect();
    let result = sqlx::query(
        "WITH expired AS (
             UPDATE checklist.uploads SET state='expired',revision=revision+1
             WHERE id=ANY($1) RETURNING object_id
         )
         UPDATE checklist.objects SET state='expired',revision=revision+1,updated_at=clock_timestamp()
         WHERE id IN (SELECT object_id FROM expired)",
    ).bind(&expired).execute(db).await?;
    Ok(result.rows_affected() != 0)
}
