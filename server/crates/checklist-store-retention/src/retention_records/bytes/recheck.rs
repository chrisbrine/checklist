use super::jobs;
use super::{ByteScope, CleanupTarget, RecheckScan, inventory, require_archive_backup};
use crate::retention_records::{lock_corpus, lock_work, purge, safe_ticket, ticket};
use checklist_store_core::Error;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

/// Parameters for a fenced cleanup-worker recheck of one exact object item.
pub struct ExactRecheck<'a> {
    pub project: &'a str,
    pub job: &'a str,
    pub object: Uuid,
    pub own_intent: Option<Uuid>,
    pub archive: bool,
}

/// Archive/Done holds may be added after planning. Recheck eligibility under
/// the corpus and work fences before the exact object's irreversible admission.
pub async fn recheck_ticket_item(
    db: &mut PgConnection,
    project: &str,
    job: &str,
    object: Uuid,
    own_intent: Option<Uuid>,
) -> Result<CleanupTarget, Error> {
    recheck(db, project, job, object, own_intent, false)
        .await
        .map_err(compatibility_recheck_error)
}

pub(in crate::retention_records) fn compatibility_recheck_error(error: Error) -> Error {
    if matches!(error, Error::CleanupBackupRequired) {
        Error::RetentionUnproved
    } else {
        error
    }
}

pub(in crate::retention_records) async fn recheck(
    db: &mut PgConnection,
    project: &str,
    job: &str,
    object: Uuid,
    own_intent: Option<Uuid>,
    archive: bool,
) -> Result<CleanupTarget, Error> {
    let req = ExactRecheck {
        project,
        job,
        object,
        own_intent,
        archive,
    };
    recheck_with_scan(db, req, None).await
}

pub async fn recheck_with_scan(
    db: &mut PgConnection,
    req: ExactRecheck<'_>,
    scan: Option<&RecheckScan>,
) -> Result<CleanupTarget, Error> {
    let earlier = scan.map(|s| &s.previews);
    // FOR UPDATE excludes new references, holds, and cancellation until
    // the caller has finished durable removal admission.
    lock_corpus(db).await?;
    lock_work(db, req.project).await?;
    let job_target =
        jobs::admitted_target(db, req.project, req.job, req.object, req.archive).await?;
    validate_ticket(
        db,
        req.project,
        &job_target.task,
        &job_target.cause,
        &job_target.detail,
        req.archive,
    )
    .await?;
    let own = if !req.archive && job_target.cause != "task_purge" {
        Some(
            purge::exclusive(db, req.project, &job_target.task, earlier)
                .await
                .map_err(|_| Error::RetentionUnproved)?,
        )
    } else {
        None
    };
    let byte_scope = if req.archive {
        ByteScope::Archive
    } else {
        ByteScope::Ticket(own.as_ref())
    };
    let current = inventory(
        db,
        req.project,
        &job_target.task,
        byte_scope,
        (Some(req.object), req.own_intent),
        earlier,
    )
    .await
    .map_err(|_| Error::RetentionUnproved)?
    .into_iter()
    .find(|item| item.object_id == req.object)
    .ok_or(Error::RetentionUnproved)?;
    verify_target_result(db, req, &job_target, current).await
}

async fn verify_target_result(
    db: &mut PgConnection,
    req: ExactRecheck<'_>,
    job_target: &jobs::JobTarget,
    current: CleanupTarget,
) -> Result<CleanupTarget, Error> {
    if !matches_target(
        &current,
        &job_target.target,
        job_target.cause == "task_purge",
    ) {
        return Err(Error::RetentionUnproved);
    }
    if let Some(reason) = current.reason.as_deref() {
        return Err(if reason == "backup_required" {
            Error::CleanupBackupRequired
        } else {
            Error::RetentionUnproved
        });
    }
    if req.archive {
        require_archive_backup(db, req.object, &job_target.target).await?;
    }
    // 4B checks and pins the exact independently verified backup and Trash
    // bytes. A backup catalog row alone cannot establish actual bytes.
    Ok(current)
}

async fn validate_ticket(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    cause: &str,
    detail: &Value,
    archive: bool,
) -> Result<(), Error> {
    if cause == "task_purge" {
        let purged: bool = sqlx::query_scalar(
            "SELECT purged FROM checklist.tickets WHERE project_id=$1 AND id=$2",
        )
        .bind(project)
        .bind(task)
        .fetch_one(&mut *db)
        .await?;
        if !purged {
            return Err(Error::RetentionUnproved);
        }
        return Ok(());
    }
    let current = ticket(db, project, task)
        .await
        .map_err(|_| Error::RetentionUnproved)?;
    safe_ticket(db, project, &current, true)
        .await
        .map_err(|_| Error::RetentionUnproved)?;
    let settings: (i64, bool) = sqlx::query_as(
        "SELECT settings_revision::bigint,done_evidence_enabled FROM checklist.projects WHERE id=$1",
    )
    .bind(project)
    .fetch_one(&mut *db)
    .await?;
    if !ticket_matches_job(detail, &current, settings, archive) {
        return Err(Error::RetentionUnproved);
    }
    Ok(())
}

fn ticket_matches_job(
    detail: &Value,
    current: &crate::retention_records::Ticket,
    settings: (i64, bool),
    archive: bool,
) -> bool {
    if detail["task_revision"].as_i64() != Some(current.revision)
        || detail["settings_revision"].as_i64() != Some(settings.0)
    {
        return false;
    }
    if archive {
        current.data["archived"] == true
    } else {
        settings.1
            && matches!(
                current.data["category"].as_str(),
                Some("done" | "completed")
            )
    }
}

fn matches_target(current: &CleanupTarget, target: &CleanupTarget, purge: bool) -> bool {
    // Purge removes the attachment record but leaves its immutable object.
    current.revision == target.revision
        && current.size == target.size
        && current.sha256 == target.sha256
        && current.kind == target.kind
        && (purge
            || (current.attachment_id == target.attachment_id
                && current.attachment_revision == target.attachment_revision))
}
