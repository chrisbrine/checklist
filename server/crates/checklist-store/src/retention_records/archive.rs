use super::{Ticket, bytes, digest, failure, revision, safe_ticket, ticket};
use crate::{Error, projects::Fault};
use checklist_domain::retention_records::{ArchivePolicy, Original, select};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::HashMap;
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
) -> Result<Plan, Fault> {
    let ticket = ticket(db, project, lookup).await?;
    let (settings_revision, settings): (i64, Option<Value>) = sqlx::query_as(
        "SELECT settings_revision::bigint,details->'archive_storage' FROM checklist.projects WHERE id=$1",
    ).bind(project).fetch_one(&mut *db).await?;
    let policy: ArchivePolicy = settings
        .map(serde_json::from_value)
        .transpose()
        .map_err(|_| failure("STORAGE_SETTINGS_INVALID"))?
        .unwrap_or_default();

    let mut objects = bytes::inventory(
        db,
        project,
        &ticket.id,
        bytes::ByteScope::Archive,
        None,
        None,
    )
    .await?;
    let protection = match safe_ticket(db, project, &ticket, true).await {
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
    let facts = objects
        .iter()
        .map(|row| Original {
            id: row.attachment_id.as_deref().unwrap_or_default(),
            bytes: row.size,
            held: row.reason.is_some(),
        })
        .collect();
    let chosen = select(policy, facts).ok_or_else(|| failure("STORAGE_SETTINGS_INVALID"))?;
    if chosen.ids.len() > MAX_ARCHIVE_ITEMS {
        return Err(failure("CLEANUP_JOB_TOO_LARGE"));
    }
    let by_attachment: HashMap<_, _> = objects
        .iter()
        .filter(|object| object.reason.is_none())
        .filter_map(|object| object.attachment_id.as_deref().map(|id| (id, object)))
        .collect();
    let items = chosen
        .ids
        .iter()
        .map(|id| by_attachment.get(id).copied().cloned())
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| failure("CLEANUP_INVENTORY_LIMIT"))?;
    let fingerprint = digest(&(
        incarnation,
        project,
        &ticket.data,
        settings_revision,
        policy,
        &objects,
    ))?;
    let summary = json!({
        "project_id":project,"task_id":ticket.id,"task_revision":ticket.revision,
        "settings_revision":settings_revision,"archive_storage":policy,
        "attachment_ids":chosen.ids, "clean_bytes":chosen.selected_bytes, "retained_bytes":chosen.retained_bytes,
        "held_bytes":chosen.held_bytes, "budget_excess_bytes":chosen.budget_excess_bytes,
        "holds":objects.iter().filter_map(|object| object.reason.as_ref().map(|reason| json!({
            "attachment_id":object.attachment_id,"logical_bytes":object.size,"reasons":[reason]
        }))).collect::<Vec<_>>(),
        "grace_seconds":30,"physical_reclamation":"unmeasured","backup_retained_physical_bytes":null,
    });
    Ok(Plan {
        ticket,
        items,
        settings_revision,
        fingerprint,
        summary,
    })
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
    // Even a plan with no selected items must match a supplied preview.
    let preview = if !plan.items.is_empty() || args.get("cleanup_preview_id").is_some() {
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
    };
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

pub(super) async fn save_settings(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
) -> Result<Value, Fault> {
    let policy: ArchivePolicy = serde_json::from_value(args["archive_storage"].clone())
        .map_err(|_| failure("INVALID_INPUT"))?;
    if !policy.is_valid() {
        return Err(failure("INVALID_INPUT"));
    }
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

pub(super) async fn job(db: &mut PgConnection, project: &str, id: &str) -> Result<Value, Error> {
    sqlx::query_scalar(
        "SELECT jsonb_build_object('id',j.id,'project_id',j.project_id,'task_id',j.task_id,'revision',j.revision,
            'state',j.state,'created_at',j.created_at,'updated_at',j.updated_at,
            'not_before',j.details->'not_before','cleanup_preview_id',j.details->'cleanup_preview_id',
            'can_cancel_remaining',j.state NOT IN ('canceled','completed'),
            'selected_logical_original_bytes',j.selected_bytes,'removed_logical_original_bytes',j.cleared_bytes,
            'physical_reclamation','unmeasured','backup_retained_physical_bytes',NULL,
            'backup_retention_observation','unavailable','items',COALESCE(i.items,'[]'::jsonb))
         FROM checklist.storage_jobs j
         CROSS JOIN LATERAL (
            SELECT jsonb_agg(descriptor||jsonb_build_object('state',state,'reason',reason) ORDER BY ordinal) AS items
            FROM checklist.storage_job_items WHERE job_id=j.id AND section='originals'
         ) i
         WHERE j.project_id=$1 AND j.id=$2 AND j.kind='archive_cleanup'",
    ).bind(project).bind(id).fetch_optional(db).await?.ok_or(Error::NotFound)
}

pub(super) async fn list(db: &mut PgConnection, project: &str, task: &str) -> Result<Value, Error> {
    let task = crate::tickets::task_ref(db, project, task).await?;
    let task = task["id"].as_str().ok_or(Error::Conflict)?;
    let ids: Vec<(String, i64)> = sqlx::query_as(
        "SELECT id::text,count(*) OVER() FROM checklist.storage_jobs
         WHERE project_id=$1 AND task_id=$2 AND kind='archive_cleanup'
         ORDER BY storage_order DESC LIMIT 20",
    )
    .bind(project)
    .bind(task)
    .fetch_all(&mut *db)
    .await?;
    let count = ids.first().map_or(0, |entry| entry.1);
    let mut rows = Vec::new();
    for (id, _) in ids {
        rows.push(job(db, project, &id).await?);
    }
    Ok(json!({"cleanup_jobs":rows,"total_count":count,"complete":count<=20}))
}

pub(super) async fn change_job(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    retry: bool,
) -> Result<Value, Fault> {
    let id = args["cleanup_job_id"].as_str().ok_or(Error::InvalidInput)?;
    let (rev, state): (i64, String) = sqlx::query_as(
        "SELECT revision::bigint,state FROM checklist.storage_jobs
         WHERE project_id=$1 AND id=$2 AND kind='archive_cleanup' FOR UPDATE",
    )
    .bind(project)
    .bind(id)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::NotFound)?;
    revision(args, rev)?;
    if retry {
        if state != "suspended" {
            return Err(failure("CLEANUP_RETRY_REFUSED"));
        }
        let not_before: String = sqlx::query_scalar(
            "UPDATE checklist.storage_jobs SET revision=revision+1,state='queued',updated_at=clock_timestamp(),
                 details=jsonb_set(details::jsonb,'{not_before}',to_jsonb(clock_timestamp()+interval '30 seconds'))
             WHERE id=$1 RETURNING details->>'not_before'",
        ).bind(id).fetch_one(&mut *db).await?;
        sqlx::query(
            "UPDATE checklist.storage_job_items SET state='pending',reason=NULL
             WHERE job_id=$1 AND state IN ('suspended','held')",
        )
        .bind(id)
        .execute(&mut *db)
        .await?;
        bytes::enqueue_worker(db, project, id, &not_before).await?;
    } else {
        cancel(db, project, id).await?;
    }
    Ok(job(db, project, id).await?)
}

async fn cancel(db: &mut PgConnection, project: &str, id: &str) -> Result<(), Error> {
    // The item recheck uses this same lock order (project work then corpus
    // then exact job). A durable admission may still reconcile after cancel.
    sqlx::query(
        "UPDATE checklist.storage_job_items item SET state='canceled',reason=NULL
         FROM checklist.storage_jobs j WHERE j.id=item.job_id AND j.project_id=$1 AND j.id=$2
           AND j.state NOT IN ('canceled','completed') AND item.section='originals'
           AND item.state NOT IN ('canceled','removed','already_missing','retained')
           AND NOT EXISTS (SELECT FROM checklist.object_removal_intents intent
                            WHERE intent.object_id=item.object_id AND intent.state='admitted')",
    )
    .bind(project)
    .bind(id)
    .execute(&mut *db)
    .await?;
    sqlx::query(
        "UPDATE checklist.storage_jobs SET revision=revision+1,state='canceled',updated_at=clock_timestamp(),
             completed_at=clock_timestamp()
         WHERE project_id=$1 AND id=$2 AND state NOT IN ('canceled','completed')",
    ).bind(project).bind(id).execute(&mut *db).await?;
    sqlx::query(
        "UPDATE checklist.worker_jobs SET state='complete' WHERE kind='retention_bytes'
             AND project_id=$1 AND target_id=$2 AND state='ready'",
    )
    .bind(project)
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
}

/// Call from the unarchive transaction after the project's work fence is held.
pub async fn cancel_for_unarchive(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<(), Error> {
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT id::text FROM checklist.storage_jobs WHERE project_id=$1 AND task_id=$2
            AND kind='archive_cleanup' AND state NOT IN ('canceled','completed') FOR UPDATE",
    )
    .bind(project)
    .bind(task)
    .fetch_all(&mut *db)
    .await?;
    for id in ids {
        cancel(db, project, &id).await?;
    }
    Ok(())
}

pub async fn recheck_archive_item(
    db: &mut PgConnection,
    project: &str,
    job: &str,
    object: Uuid,
    own_intent: Option<Uuid>,
) -> Result<bytes::CleanupTarget, Error> {
    bytes::recheck(db, project, job, object, own_intent, true)
        .await.map_err(bytes::compatibility_recheck_error)
}
