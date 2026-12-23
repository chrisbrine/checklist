use super::{
    Backup, Error, ExactItem, ExactPrescan, Intent, Item, ObjectRow, RecheckCall, RecheckExact,
    WorkerPermit,
};
use crate::cleanup::{capture_active, primary, schedule};
use sqlx::{Connection, PgConnection};
use uuid::Uuid;

pub(super) async fn blocked(db: &mut PgConnection, object: Uuid) -> Result<bool, Error> {
    Ok(capture_active(db).await?
        || sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.backup_capture_locators
                           WHERE object_id=$1 AND released_at IS NULL)",
        )
        .bind(object)
        .fetch_one(db)
        .await?)
}

/// Run the domain prescan at a read-only snapshot before acquiring the corpus fence.
pub(super) async fn exact_prescan(
    db: &mut PgConnection,
    incarnation: Uuid,
    permit: WorkerPermit,
    recheck: Option<RecheckExact>,
) -> Result<Option<(Uuid, ExactPrescan)>, Error> {
    let Some(recheck) = recheck else {
        return Ok(None);
    };
    let mut snap = db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *snap)
        .await?;
    primary(&mut snap, incarnation).await?;
    let mut out = None;
    if let Some(job) = exact_scope(&mut snap, permit, false).await?
        && let Some(item) = exact_next(&mut snap, &job, permit.job_id).await?
        && !item.admitted
    {
        let mut scan = None;
        recheck(&mut snap, &job, &item, RecheckCall::Prescan(&mut scan)).await?;
        out = scan.map(|s| (item.object_id, s));
    }
    snap.commit().await?;
    Ok(out)
}

pub(super) async fn exact_scope(
    db: &mut PgConnection,
    permit: WorkerPermit,
    lock_fences: bool,
) -> Result<Option<String>, Error> {
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT w.target_id::text,w.project_id::text FROM checklist.worker_jobs w
         JOIN checklist.storage_jobs j ON (j.project_id,j.id)=(w.project_id,w.target_id)
         WHERE w.id=$1 AND w.lease_owner=$2 AND w.lease_epoch=$3 AND w.kind='retention_bytes'
           AND w.state='leased' AND w.lease_until>clock_timestamp() AND w.dedupe_key=w.target_id
           AND (j.kind IN ('archive_cleanup','ticket_object_delete') OR j.cause='media_round_delete')",
    )
    .bind(permit.job_id)
    .bind(permit.owner)
    .bind(permit.epoch)
    .fetch_optional(&mut *db)
    .await?;
    let Some((job, project)) = row else {
        return Ok(None);
    };
    if lock_fences {
        sqlx::query("SELECT epoch FROM checklist.store_removal_fence FOR SHARE")
            .execute(&mut *db)
            .await?;
        sqlx::query_scalar::<_, i64>(
            "SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$1 FOR SHARE",
        )
        .bind(project)
        .fetch_one(db)
        .await?;
    }
    Ok(Some(job))
}

pub(super) async fn exact_next(
    db: &mut PgConnection,
    job: &str,
    worker: Uuid,
) -> Result<Option<ExactItem>, Error> {
    Ok(sqlx::query_as(
        "SELECT j.project_id::text,j.task_id::text AS ticket_id,COALESCE(j.cause,j.kind) AS cause,i.section,i.ordinal,i.object_id,
                (i.descriptor->>'revision')::bigint AS revision,i.size::bigint,i.sha256::bytea,
                (admitted.id IS NOT NULL) AS admitted
         FROM checklist.storage_jobs j JOIN checklist.storage_job_items i ON i.job_id=j.id
         LEFT JOIN checklist.object_removal_intents admitted ON admitted.object_id=i.object_id
            AND admitted.cleanup_worker_id=$2 AND admitted.state='admitted'
         WHERE j.id=$1 AND i.section IN ('files','originals') AND i.state='pending'
           AND (admitted.id IS NOT NULL OR (j.state IN ('queued','running')
             AND COALESCE((j.details->>'not_before')::timestamptz <= clock_timestamp(),true)))
         ORDER BY (admitted.id IS NULL),
            -- A file with a running lease waits, and the others go first.
            EXISTS(SELECT FROM checklist.storage_holds h WHERE h.object_id=i.object_id AND h.kind='reader'
                AND h.state='active' AND h.expires_at>clock_timestamp() OFFSET 0),
            i.section,i.ordinal LIMIT 1",
    ).bind(job).bind(worker).fetch_optional(db).await?)
}

pub(super) async fn lock_exact_receipt(db: &mut PgConnection, job: &str) -> Result<(), Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT id::text FROM checklist.storage_jobs WHERE id=$1 FOR UPDATE",
    )
    .bind(job)
    .fetch_one(db)
    .await?;
    Ok(())
}

pub(super) type RecheckBinding<'a> = (RecheckExact, Option<&'a (dyn std::any::Any + Send + Sync)>);

pub(super) async fn exact_recheck(
    db: &mut PgConnection,
    job: &str,
    item: &Item,
    existing: Option<&Intent>,
    permit: WorkerPermit,
    hook: Option<RecheckBinding<'_>>,
) -> Result<Option<(&'static str, &'static str)>, Error> {
    let (Item::Exact(item), Some((recheck, prescan))) = (item, hook) else {
        return Ok(None);
    };
    let own = existing
        .filter(|prior| prior.cleanup_worker_id == Some(permit.job_id))
        .map(|prior| prior.id);
    // A lease outlives its transfer grant. A file of a deleted round waits for the end of both.
    let reader: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.transfer_grants g WHERE g.object_id=$1 AND g.method='GET'
             AND (g.expires_at>clock_timestamp() OR EXISTS(SELECT FROM checklist.transfer_admissions a
                     WHERE a.grant_id=g.id AND a.finished_at IS NULL AND a.deadline>clock_timestamp())))
         OR ($2 AND EXISTS(SELECT FROM checklist.storage_holds h WHERE h.object_id=$1
             AND h.kind='reader' AND h.state='active' AND h.expires_at>clock_timestamp()))",
    ).bind(item.object_id).bind(item.cause=="media_round_delete").fetch_one(&mut *db).await?;
    if reader {
        return Err(Error::Busy);
    }
    if blocked(db, item.object_id).await? {
        return Err(Error::CaptureBlocked);
    }
    let reason = recheck(db, job, item, RecheckCall::Fenced(own, prescan)).await?;
    lock_exact_receipt(db, job).await?;
    Ok(reason.map(|reason| ("newly_held", reason)))
}

pub(super) async fn record(
    db: &mut PgConnection,
    job: &str,
    ordinal: i64,
    item: &Item,
    state: &str,
    reason: Option<&str>,
) -> Result<(), Error> {
    let item = match item {
        Item::Scheduled(item) => {
            return schedule::record(db, job, ordinal, item, state, reason).await;
        }
        Item::Exact(item) => item,
    };
    let moved = state == "removed";
    let state = if moved { "moved" } else { "retained" };
    let changed = sqlx::query(
        "WITH settled AS (
           UPDATE checklist.storage_job_items
           SET state=$5,reason=$6 WHERE job_id=$1 AND section=$2 AND ordinal=$3 AND object_id=$4 AND state='pending'
           RETURNING size::bigint AS size
         ) UPDATE checklist.storage_jobs j SET processed_count=processed_count+1,revision=revision+1,
             cleared_bytes=COALESCE(cleared_bytes,0)+CASE WHEN $7 THEN settled.size ELSE 0 END,
             retained_bytes=COALESCE(retained_bytes,0)+CASE WHEN $7 THEN 0 ELSE settled.size END,
             state=CASE WHEN j.state='canceled' THEN j.state WHEN processed_count+1=item_count THEN 'completed' ELSE 'running' END,
             completed_at=CASE WHEN j.state='canceled' THEN completed_at WHEN processed_count+1=item_count THEN clock_timestamp() END,
             updated_at=clock_timestamp(),summary=summary || jsonb_build_object(
               'pending_count',greatest(COALESCE((summary->>'pending_count')::bigint,0)-1,0),
               'pending_bytes',greatest(COALESCE((summary->>'pending_bytes')::bigint,0)-settled.size,0),
               'retained_count',COALESCE((summary->>'retained_count')::bigint,0)+CASE WHEN $7 THEN 0 ELSE 1 END,
               'retained_bytes',COALESCE(retained_bytes,0)+CASE WHEN $7 THEN 0 ELSE settled.size END,
               'retained_reasons',COALESCE(summary->'retained_reasons','{}'::jsonb) || CASE WHEN $6::text IS NULL
                 THEN '{}'::jsonb ELSE jsonb_build_object($6::text,jsonb_build_object(
                    'count',COALESCE((summary->'retained_reasons'->$6::text->>'count')::bigint,0)+1,
                    'bytes',COALESCE((summary->'retained_reasons'->$6::text->>'bytes')::bigint,0)+settled.size)) END)
         FROM settled WHERE j.id=$1 AND j.project_id=$8",
    ).bind(job).bind(&item.section).bind(ordinal).bind(item.object_id).bind(state).bind(reason)
        .bind(moved).bind(&item.project_id).execute(db).await?.rows_affected();
    (changed == 1).then_some(()).ok_or(Error::Changed)
}

pub(super) async fn lock_object(
    db: &mut PgConnection,
    item: &Item,
) -> Result<Option<ObjectRow>, Error> {
    let (project, ticket) = item.scope();
    sqlx::query("SELECT 1 FROM checklist.projects WHERE id=$1 FOR SHARE")
        .bind(project)
        .execute(&mut *db)
        .await?;
    sqlx::query("SELECT 1 FROM checklist.tickets WHERE project_id=$1 AND id=$2 FOR SHARE")
        .bind(project)
        .bind(ticket)
        .execute(&mut *db)
        .await?;
    Ok(sqlx::query_as(
        "SELECT o.id,o.project_id::text,o.ticket_id::text,o.revision::bigint,o.object_version::bigint,
                p.policy_revision::bigint,p.settings_revision::bigint,t.revision::bigint AS ticket_revision,
                o.size::bigint,o.sha256::bytea,o.bucket,o.object_key,o.provider_version,o.state,o.retain_until,
                t.closed_at IS NOT NULL AND (t.purged OR coalesce(s.category IN ('done','completed','canceled','cancelled'),false)) AS closed,
                checklist.clear_object_reason_v2(o,clock_timestamp()) AS reason
         FROM checklist.objects o LEFT JOIN checklist.tickets t ON (o.project_id,o.ticket_id)=(t.project_id,t.id)
         JOIN checklist.projects p ON p.id=o.project_id
         LEFT JOIN checklist.statuses s ON (s.project_id,s.id)=(t.project_id,t.status_id)
         WHERE o.id=$1 AND o.project_id=$2 AND o.ticket_id IS NOT DISTINCT FROM $3::text AND o.bucket_role='managed'
         FOR UPDATE OF o NOWAIT",
    ).bind(item.id()).bind(project).bind(ticket).fetch_optional(db).await?)
}

pub(super) async fn intent_for(db: &mut PgConnection, id: Uuid) -> Result<Option<Intent>, Error> {
    Ok(sqlx::query_as(
        "SELECT id,object_id,live_revision::bigint,live_locator::jsonb,trash_locator::jsonb,state,
                cleanup_worker_id,backup_id::text
         FROM checklist.object_removal_intents
         WHERE object_id=$1 AND state IN ('copying','verified','admitted') FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(db)
    .await?)
}

pub(super) async fn abandon(
    db: &mut PgConnection,
    intent: Option<&Intent>,
    permit: WorkerPermit,
) -> Result<(), Error> {
    if let Some(i) = intent.filter(|i| i.cleanup_worker_id == Some(permit.job_id)) {
        sqlx::query(
            "UPDATE checklist.object_removal_intents SET state='abandoned',finished_at=clock_timestamp()
             WHERE id=$1 AND object_id=$2 AND state IN ('copying','verified')",
        )
        .bind(i.id)
        .bind(i.object_id)
        .execute(db)
        .await?;
    }
    Ok(())
}

pub(super) async fn proof_for(
    db: &mut PgConnection,
    object: &ObjectRow,
    backup: Option<&str>,
) -> Result<Option<Backup>, Error> {
    Ok(sqlx::query_as(include_str!("proof_for.sql"))
        .bind(object.id)
        .bind(object.size)
        .bind(&object.sha256)
        .bind(backup)
        .fetch_optional(db)
        .await?)
}

pub(super) async fn live_worker(
    db: &mut PgConnection,
    permit: WorkerPermit,
    kind: &str,
) -> Result<String, Error> {
    sqlx::query_scalar(
        "SELECT target_id::text FROM checklist.worker_jobs
         WHERE id=$1 AND lease_owner=$2 AND lease_epoch=$3 AND kind=$4 AND state='leased'
           AND lease_until>clock_timestamp() FOR UPDATE",
    )
    .bind(permit.job_id)
    .bind(permit.owner)
    .bind(permit.epoch)
    .bind(kind)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Forbidden)
}
