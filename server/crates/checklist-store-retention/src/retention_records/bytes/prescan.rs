use super::super::{preview_refs, purge};
use checklist_store_core::Error;
use checklist_store_projects::Fault;
use futures_util::TryStreamExt;
use sqlx::PgConnection;
use std::collections::HashSet;
use uuid::Uuid;

/// Snapshot prescan for one exact cleanup-worker object recheck, prepared
/// before `lock_object_retention` takes `epic_reference_fence FOR UPDATE`.
pub struct RecheckScan {
    pub(super) previews: preview_refs::PreviewScan,
}

/// Run the store-wide `preview_refs` corpus scans for an exact cleanup-worker
/// item at a read-only snapshot, before taking `epic_reference_fence FOR UPDATE`.
pub async fn prescan_recheck(
    db: &mut PgConnection,
    project: &str,
    job: &str,
    object: Uuid,
    archive: bool,
) -> Result<Option<RecheckScan>, Error> {
    let kind = if archive {
        "archive_cleanup"
    } else {
        "ticket_object_delete"
    };
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT j.task_id::text,j.cause
         FROM checklist.storage_jobs j JOIN checklist.storage_job_items i ON i.job_id=j.id
         WHERE j.project_id=$1 AND j.id=$2 AND i.object_id=$3 AND i.state='pending'
           AND j.kind=$4 AND j.state IN ('queued','running')",
    )
    .bind(project)
    .bind(job)
    .bind(object)
    .bind(kind)
    .fetch_optional(&mut *db)
    .await?;
    let Some((task, cause)) = row else {
        return Ok(None);
    };
    let mut targets = if !archive && cause != "task_purge" {
        match purge::owned_rows(db, project, &task).await {
            Ok(owned) => purge::target_tokens(&owned, Some(&task)),
            Err(Fault::Rule(..)) => return Ok(None),
            Err(Fault::Store(error)) => return Err(error),
        }
    } else {
        HashSet::new()
    };
    extend_one_object_targets(db, project, &task, object, archive, &mut targets).await?;
    match preview_refs::prescan(db, targets).await {
        Ok(previews) => Ok(Some(RecheckScan { previews })),
        Err(Fault::Rule(..)) => Ok(None),
        Err(Fault::Store(error)) => Err(error),
    }
}

/// Collect the object IDs, object keys, and (for archive plans) managed
/// attachment IDs that `bytes::references::holds` matches for a ticket.
pub(in super::super) async fn extend_ticket_object_targets(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    archive: bool,
    targets: &mut HashSet<String>,
) -> Result<(), Fault> {
    let mut rows = sqlx::query_as::<_, (String, String)>(
        "SELECT id::text,object_key FROM checklist.objects
         WHERE project_id=$1 AND ticket_id=$2 AND bucket_role='managed' AND state='available'
         ORDER BY id",
    )
    .bind(project)
    .bind(task)
    .fetch(&mut *db);
    while let Some((id, key)) = rows.try_next().await? {
        targets.insert(id);
        targets.insert(key);
    }
    drop(rows);
    if archive {
        let mut attachments = sqlx::query_scalar::<_, String>(
            "SELECT id::text FROM checklist.attachments
             WHERE project_id=$1 AND task_id=$2 AND mode='managed' AND NOT unlinked
             ORDER BY id",
        )
        .bind(project)
        .bind(task)
        .fetch(&mut *db);
        while let Some(id) = attachments.try_next().await? {
            targets.insert(id);
        }
    }
    Ok(())
}

async fn extend_one_object_targets(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    object: Uuid,
    archive: bool,
    targets: &mut HashSet<String>,
) -> Result<(), Error> {
    let row: Option<String> = sqlx::query_scalar(
        "SELECT object_key FROM checklist.objects
         WHERE id=$1 AND project_id=$2 AND ticket_id=$3
           AND bucket_role='managed' AND state='available'",
    )
    .bind(object)
    .bind(project)
    .bind(task)
    .fetch_optional(&mut *db)
    .await?;
    if let Some(key) = row {
        targets.insert(object.to_string());
        targets.insert(key);
    }
    if archive {
        let attachments: Vec<String> = sqlx::query_scalar(
            "SELECT ref_id::text FROM checklist.object_references
             WHERE object_id=$1 AND ref_kind='attachment' AND project_id=$2 AND ticket_id=$3
               AND active",
        )
        .bind(object)
        .bind(project)
        .bind(task)
        .fetch_all(&mut *db)
        .await?;
        targets.extend(attachments);
    }
    Ok(())
}
