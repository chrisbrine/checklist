mod plan;

use super::{Ticket, bytes, digest, failure, preview_refs, revision, safe_ticket, ticket};
use checklist_domain::retention_records::ArchivePolicy;
use checklist_store_core::Error;
use checklist_store_projects::Fault;
pub use checklist_store_retention_effects::cancel_for_unarchive;
use checklist_store_retention_effects::{
    cancel_archive_job as cancel, cleanup_job_ids, cleanup_job_json, lock_cleanup_job,
    retry_cleanup_job,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

const MAX_ARCHIVE_ITEMS: usize = 256;

pub(super) struct Plan {
    pub ticket: Ticket,
    pub settings_revision: i64,
    fingerprint: String,
    items: Vec<bytes::CleanupTarget>,
    summary: Value,
}

pub(super) async fn plan(
    db: &mut PgConnection,
    project: &str,
    lookup: &str,
    incarnation: Uuid,
    earlier: Option<&preview_refs::PreviewScan>,
) -> Result<Plan, Fault> {
    let ticket = ticket(db, project, lookup).await?;
    let (settings_revision, settings): (i64, Option<Value>) = sqlx::query_as(
        "SELECT settings_revision::bigint,details->'archive_storage' FROM checklist.projects WHERE id=$1",
    )
    .bind(project)
    .fetch_one(&mut *db)
    .await?;
    let policy: ArchivePolicy = settings
        .map(serde_json::from_value)
        .transpose()
        .map_err(|_| failure("STORAGE_SETTINGS_INVALID"))?
        .unwrap_or_default();
    let objects = archive_inventory(db, project, &ticket, earlier).await?;
    plan::build_plan(
        project,
        incarnation,
        ticket,
        settings_revision,
        policy,
        objects,
    )
}

async fn archive_inventory(
    db: &mut PgConnection,
    project: &str,
    ticket: &Ticket,
    earlier: Option<&preview_refs::PreviewScan>,
) -> Result<Vec<bytes::CleanupTarget>, Fault> {
    let mut objects = bytes::inventory(
        db,
        project,
        &ticket.id,
        bytes::ByteScope::Archive,
        (None, None),
        earlier,
    )
    .await?;
    let protection = match safe_ticket(db, project, ticket, true).await {
        Ok(()) => None,
        Err(Fault::Store(error)) => return Err(error.into()),
        Err(Fault::Rule("OWNER_REQUEST_PENDING", _)) => Some("pendingHumanInspection"),
        Err(Fault::Rule("SOURCE_EXECUTION_ACTIVE", _)) => Some("activeBuild"),
        Err(Fault::Rule(_, _)) => Some("activeWork"),
    };
    for object in &mut objects {
        if let Some(reason) = protection {
            object.reason.get_or_insert_with(|| reason.into());
        }
    }
    Ok(objects)
}

pub(super) async fn preview(
    db: &mut PgConnection,
    project: &str,
    plan: &Plan,
) -> Result<Value, Fault> {
    let existing: Option<String> = sqlx::query_scalar(
        "SELECT preview_id::text FROM checklist.cleanup_previews
         WHERE project_id=$1 AND task_id=$2 AND plan_fingerprint=$3 AND NOT historical
           AND applied_job_id IS NULL AND task_revision=$4 AND settings_revision=$5
           AND created_at>=statement_timestamp()-interval '24 hours'
         ORDER BY created_at DESC,id LIMIT 1",
    )
    .bind(project)
    .bind(&plan.ticket.id)
    .bind(&plan.fingerprint)
    .bind(plan.ticket.revision)
    .bind(plan.settings_revision)
    .fetch_optional(&mut *db)
    .await?;
    let id = if let Some(id) = existing {
        id
    } else {
        let id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO checklist.cleanup_previews
             (project_id,id,preview_id,task_id,revision,task_revision,settings_revision,plan_fingerprint,
              created_at,expires_at,historical,details)
             VALUES ($1,$2,$2,$3,1,$4,$5,$6,statement_timestamp(),statement_timestamp()+interval '24 hours',false,'{}')",
        ).bind(project).bind(&id).bind(&plan.ticket.id).bind(plan.ticket.revision)
            .bind(plan.settings_revision).bind(&plan.fingerprint).execute(db).await?;
        id
    };
    let mut result = plan.summary.clone();
    result["cleanup_job_plan_sha256"] = json!(digest(&(&id, &plan.fingerprint))?);
    result["cleanup_preview_id"] = json!(id);
    Ok(result)
}

pub(super) async fn apply(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    plan: &Plan,
) -> Result<(Value, bool), Fault> {
    safe_ticket(db, project, &plan.ticket, false).await?;
    let task = &plan.ticket.id;
    let preview = matching_preview(db, project, args, plan).await?;
    let job = if let Some((id, preview)) = preview.filter(|_| !plan.items.is_empty()) {
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.storage_jobs WHERE project_id=$1 AND task_id=$2
               AND kind='archive_cleanup' AND state NOT IN ('canceled','completed'))",
        )
        .bind(project)
        .bind(task)
        .fetch_one(&mut *db)
        .await?;
        if active {
            return Err(failure("CLEANUP_JOB_ACTIVE"));
        }
        let queued = bytes::enqueue(
            db,
            project,
            task,
            "archive",
            json!({
                "task_revision":plan.ticket.revision+1,"settings_revision":plan.settings_revision,
                "cleanup_preview_id":id,"plan_sha256":digest(&(id,&plan.fingerprint))?,
            }),
            &plan.items,
        )
        .await?;
        sqlx::query(
            "UPDATE checklist.cleanup_previews SET applied_job_id=$3,revision=revision+1 WHERE project_id=$1 AND id=$2",
        ).bind(project).bind(preview).bind(queued["id"].as_str().ok_or(Error::Conflict)?)
            .execute(&mut *db).await?;
        Some(queued)
    } else {
        None
    };
    let reason = args["reason"]
        .as_str()
        .filter(|text| !text.trim().is_empty());
    let data: Value = sqlx::query_scalar(
        "UPDATE checklist.tickets SET archived=true,revision=revision+1,updated_at=statement_timestamp(),
             details=details||jsonb_build_object('archived_at',statement_timestamp())
         WHERE project_id=$1 AND id=$2 AND revision=$3 AND NOT purged
         RETURNING jsonb_build_object('id',id,'project_id',project_id,'key',key,'revision',revision,'archived',archived)",
    ).bind(project).bind(task).bind(plan.ticket.revision).fetch_optional(db).await?
        .ok_or_else(|| failure("CLEANUP_PREVIEW_STALE"))?;
    let wake = job.is_some();
    Ok((json!({"task":data,"cleanup_job":job,"reason":reason}), wake))
}

async fn matching_preview<'a>(
    db: &mut PgConnection,
    project: &str,
    args: &'a Value,
    plan: &Plan,
) -> Result<Option<(&'a str, String)>, Fault> {
    let task = &plan.ticket.id;
    // Even a plan with no selected items must match a supplied preview.
    Ok(
        if !plan.items.is_empty() || args.get("cleanup_preview_id").is_some() {
            let id = args["cleanup_preview_id"]
                .as_str()
                .ok_or_else(|| failure("CLEANUP_PREVIEW_REQUIRED"))?;
            let preview: Option<String> = sqlx::query_scalar(
            "SELECT id::text FROM checklist.cleanup_previews
             WHERE project_id=$1 AND preview_id=$2 AND task_id=$3 AND task_revision=$4
               AND settings_revision=$5 AND plan_fingerprint=$6 AND applied_job_id IS NULL
               AND NOT historical AND created_at>=statement_timestamp()-interval '24 hours' FOR UPDATE",
        )
        .bind(project)
        .bind(id)
        .bind(task)
        .bind(plan.ticket.revision)
        .bind(plan.settings_revision)
        .bind(&plan.fingerprint)
        .fetch_optional(&mut *db)
        .await?;
            Some((
                id,
                preview.ok_or_else(|| failure("CLEANUP_PREVIEW_REQUIRED"))?,
            ))
        } else {
            None
        },
    )
}

pub(super) async fn save_settings(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
) -> Result<Value, Fault> {
    let policy = super::inputs::settings_policy(args)?;
    let (rev, settings): (i64, i64) = sqlx::query_as(
        "SELECT revision::bigint,settings_revision::bigint FROM checklist.projects WHERE id=$1 FOR UPDATE",
    ).bind(project).fetch_optional(&mut *db).await?.ok_or(Error::NotFound)?;
    revision(args, rev)?;
    if args["settings_revision"].as_i64() != Some(settings) {
        return Err(failure("REVISION_CONFLICT"));
    }
    Ok(sqlx::query_scalar(
        "UPDATE checklist.projects SET revision=revision+1,settings_revision=settings_revision+1,
            updated_at=statement_timestamp(),details=jsonb_set(details::jsonb,'{archive_storage}',$2)
         WHERE id=$1 RETURNING jsonb_build_object('id',id,'revision',revision,'settings_revision',settings_revision,
              'archive_storage',details->'archive_storage')",
    ).bind(project).bind(json!(policy)).fetch_one(db).await?)
}

pub async fn job(db: &mut PgConnection, project: &str, id: &str) -> Result<Value, Error> {
    let raw = cleanup_job_json(db, project, id).await?;
    serde_json::from_str(&raw).map_err(|_| Error::Conflict)
}

pub async fn list(db: &mut PgConnection, project: &str, task: &str) -> Result<Value, Fault> {
    let task =
        checklist_store_projects::keys::resolve_live_task(db, project, "task_id", task).await?;
    let ids = cleanup_job_ids(db, project, &task).await?;
    let count = ids.first().map_or(0, |entry| entry.1);
    let mut rows = Vec::with_capacity(ids.len());
    for (id, _) in ids {
        rows.push(job(db, project, &id).await?);
    }
    Ok(json!({"cleanup_jobs": rows, "total_count": count, "complete": count <= 20}))
}

pub(super) async fn change_job(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    retry: bool,
) -> Result<Value, Fault> {
    let id = super::inputs::cleanup_job(args)?;
    let (rev, state) = lock_cleanup_job(db, project, id).await?;
    revision(args, rev)?;
    if retry {
        let not_before = retry_cleanup_job(db, project, id, &state)
            .await?
            .ok_or_else(|| failure("CLEANUP_RETRY_REFUSED"))?;
        bytes::enqueue_worker(db, project, id, &not_before).await?;
    } else {
        cancel(db, project, id).await?;
    }
    Ok(job(db, project, id).await?)
}

pub async fn recheck_archive_item(
    db: &mut PgConnection,
    project: &str,
    job: &str,
    object: Uuid,
    own_intent: Option<Uuid>,
) -> Result<bytes::CleanupTarget, Error> {
    bytes::recheck(db, project, job, object, own_intent, true)
        .await
        .map_err(bytes::compatibility_recheck_error)
}
