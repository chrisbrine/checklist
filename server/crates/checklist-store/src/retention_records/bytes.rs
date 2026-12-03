//! Exact object targets. Admission must also prove the independent backup
//! bytes and verified Trash copy through the object lifecycle.

use super::{LIMIT, lock_corpus, lock_work, preview_refs, purge, safe_ticket, ticket};
use crate::{Error, Store, base::Lane, projects::Fault};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::HashSet;
use uuid::Uuid;

#[derive(Debug, Clone, Deserialize, Serialize, sqlx::FromRow)]
pub struct CleanupTarget {
    pub object_id: Uuid,
    pub revision: i64,
    pub size: i64,
    pub sha256: String,
    pub kind: String,
    pub attachment_id: Option<String>,
    pub attachment_revision: Option<i64>,
    pub reason: Option<String>,
}

pub(super) enum ByteScope<'a> {
    Archive,
    Ticket(Option<&'a purge::Exclusive>),
}

#[derive(sqlx::FromRow)]
struct InventoryRow {
    #[sqlx(flatten)]
    target: CleanupTarget,
    object_key: String,
}

/// Preserve any version whose attachment/byte ownership is ambiguous. A
/// retired original remains a logical version in the objects index.
pub(super) async fn inventory(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    scope: ByteScope<'_>,
    object: Option<Uuid>,
    own_intent: Option<Uuid>,
) -> Result<Vec<CleanupTarget>, Fault> {
    let (archive, ids, sources): (bool, &[String], &[String]) = match scope {
        ByteScope::Archive => (true, &[], &[]),
        ByteScope::Ticket(None) => (false, &[], &[]),
        ByteScope::Ticket(Some(own)) => (false, &own.ids, &own.sources),
    };
    let mut rows = sqlx::query_as::<_, InventoryRow>(include_str!("objects.sql"))
        .bind(project)
        .bind(task)
        .bind(archive)
        .bind(ids)
        .bind(LIMIT + 1)
        .bind(own_intent)
        .bind(sources)
        .bind(object)
        .fetch_all(&mut *db)
        .await?;
    if rows.len() as i64 > LIMIT {
        return Err(Fault::code("CLEANUP_INVENTORY_LIMIT"));
    }
    let object_ids: Vec<_> = rows
        .iter()
        .map(|row| row.target.object_id.to_string())
        .collect();
    let mut targets = HashSet::new();
    for (row, object_id) in rows.iter().zip(&object_ids) {
        if row.target.reason.is_none() {
            targets.extend([object_id.as_str(), row.object_key.as_str()]);
            if archive {
                targets.extend(row.target.attachment_id.as_deref());
            }
        }
    }
    let mut held = HashSet::new();
    let unproved =
        match preview_refs::large_records(db, &targets, |source_project, source, _, matches| {
            if source_project != project || !sources.contains(&source) {
                held.extend(matches.into_iter().map(str::to_owned));
            }
            Ok(())
        })
        .await
        {
            Ok(()) => false,
            Err(Fault::Rule("PURGE_LIMIT", _)) => true,
            Err(error) => return Err(error),
        };
    preview_refs::matches(
        db,
        &targets,
        |source_project, source_id| {
            source_project == project
                && matches!(scope, ByteScope::Ticket(Some(own)) if own.previews.contains(source_id))
        },
        |_, _, _, matches| {
            held.extend(matches.into_iter().map(str::to_owned));
            Ok(())
        },
    )
    .await?;
    for (row, object_id) in rows.iter_mut().zip(object_ids) {
        if row.target.reason.is_none() {
            let reason = if unproved {
                Some("reference_unproved")
            } else if archive
                && row
                    .target
                    .attachment_id
                    .as_ref()
                    .is_some_and(|id| held.contains(id))
            {
                Some("held")
            } else if held.contains(&object_id) || held.contains(&row.object_key) {
                Some("shared_reference")
            } else {
                None
            };
            row.target.reason = reason.map(str::to_owned);
        }
    }
    Ok(rows.into_iter().map(|row| row.target).collect())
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

pub(super) fn compatibility_recheck_error(error: Error) -> Error {
    if matches!(error, Error::CleanupBackupRequired) {
        Error::RetentionUnproved
    } else {
        error
    }
}

pub(crate) async fn recheck(
    db: &mut PgConnection,
    project: &str,
    job: &str,
    object: Uuid,
    own_intent: Option<Uuid>,
    archive: bool,
) -> Result<CleanupTarget, Error> {
    // FOR UPDATE excludes new references, holds, and cancellation until
    // the caller has finished durable removal admission.
    lock_corpus(db).await?;
    lock_work(db, project).await?;
    let (task, cause, state, detail, descriptor): (String, String, String, Value, Value) =
        sqlx::query_as(
            "SELECT j.task_id::text,j.cause,j.state,j.details::jsonb,i.descriptor::jsonb
         FROM checklist.storage_jobs j JOIN checklist.storage_job_items i ON i.job_id=j.id
         WHERE j.project_id=$1 AND j.id=$2 AND i.object_id=$3 AND i.state='pending'
           AND j.kind=$4 AND j.state IN ('queued','running')
           AND COALESCE((j.details->>'not_before')::timestamptz <= clock_timestamp(),true)
         FOR UPDATE OF j,i",
        )
        .bind(project)
        .bind(job)
        .bind(object)
        .bind(if archive {
            "archive_cleanup"
        } else {
            "ticket_object_delete"
        })
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::NotFound)?;
    debug_assert!(state == "queued" || state == "running");
    let target: CleanupTarget =
        serde_json::from_value(descriptor).map_err(|_| Error::RetentionUnproved)?;

    if cause == "task_purge" {
        let purged: bool = sqlx::query_scalar(
            "SELECT purged FROM checklist.tickets WHERE project_id=$1 AND id=$2",
        )
        .bind(project)
        .bind(&task)
        .fetch_one(&mut *db)
        .await?;
        if !purged {
            return Err(Error::RetentionUnproved);
        }
    } else {
        let current = ticket(db, project, &task)
            .await
            .map_err(|_| Error::RetentionUnproved)?;
        safe_ticket(db, project, &current, true)
            .await
            .map_err(|_| Error::RetentionUnproved)?;
        let settings: (i64, bool) = sqlx::query_as(
            "SELECT settings_revision::bigint,done_evidence_enabled FROM checklist.projects WHERE id=$1",
        ).bind(project).fetch_one(&mut *db).await?;
        if detail["task_revision"].as_i64() != Some(current.revision)
            || detail["settings_revision"].as_i64() != Some(settings.0)
            || (archive && current.data["archived"] != true)
            || (!archive
                && (!settings.1
                    || !matches!(
                        current.data["category"].as_str(),
                        Some("done" | "completed")
                    )))
        {
            return Err(Error::RetentionUnproved);
        }
    }
    let own = if !archive && cause != "task_purge" {
        Some(
            purge::exclusive(db, project, &task)
                .await
                .map_err(|_| Error::RetentionUnproved)?,
        )
    } else {
        None
    };
    let byte_scope = if archive {
        ByteScope::Archive
    } else {
        ByteScope::Ticket(own.as_ref())
    };
    let current = inventory(db, project, &task, byte_scope, Some(object), own_intent)
        .await
        .map_err(|_| Error::RetentionUnproved)?
        .into_iter()
        .find(|item| item.object_id == object)
        .ok_or(Error::RetentionUnproved)?;
    // Purge removes the attachment record but leaves its immutable object.
    if current.revision != target.revision
        || current.size != target.size
        || current.sha256 != target.sha256
        || current.kind != target.kind
        || (cause != "task_purge"
            && (current.attachment_id != target.attachment_id
                || current.attachment_revision != target.attachment_revision))
    {
        return Err(Error::RetentionUnproved);
    }
    if let Some(reason) = current.reason.as_deref() {
        return Err(if reason == "backup_required" {
            Error::CleanupBackupRequired
        } else {
            Error::RetentionUnproved
        });
    }
    if archive {
        let has_backup: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.backup_objects b JOIN checklist.cleanup_backup_generations g
               ON g.id=b.backup_id WHERE b.object_id=$1 AND b.size=$2 AND b.sha256=decode($3,'hex'))",
        ).bind(object).bind(target.size).bind(&target.sha256).fetch_one(db).await?;
        if !has_backup {
            return Err(Error::CleanupBackupRequired);
        }
    }
    // 4B checks and pins the exact independently verified backup and Trash
    // bytes. A backup catalog row alone cannot establish actual bytes.
    Ok(current)
}

pub(super) async fn enqueue(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    cause: &str,
    details: Value,
    items: &[CleanupTarget],
) -> Result<Value, Fault> {
    let archive = cause == "archive";
    let id = Uuid::new_v4().to_string();
    let selected = items
        .iter()
        .try_fold(0_i64, |sum, item| sum.checked_add(item.size))
        .ok_or_else(|| Fault::code("CLEANUP_INVENTORY_LIMIT"))?;
    let summary = summarize(items);
    let pending = summary["pending_count"].as_i64().ok_or(Error::Conflict)?;
    let retained = items
        .iter()
        .filter(|item| item.reason.is_some())
        .map(|item| item.size)
        .sum::<i64>();
    let kind = if archive {
        "archive_cleanup"
    } else {
        "ticket_object_delete"
    };
    let state = if pending > 0 { "queued" } else { "completed" };
    let not_before = sqlx::query_scalar::<_, String>(
        "SELECT (clock_timestamp() + CASE WHEN $1 THEN interval '30 seconds' ELSE interval '0' END)::text",
    ).bind(archive).fetch_one(&mut *db).await?;
    let mut details = details;
    details["not_before"] = json!(not_before);
    crate::base::lock_record_order(db).await?;
    let receipt: Value = sqlx::query_scalar(
        "INSERT INTO checklist.storage_jobs
         (id,project_id,task_id,cause,revision,kind,state,created_at,updated_at,completed_at,
          selected_bytes,retained_bytes,cleared_bytes,item_count,processed_count,details,summary)
         VALUES ($1,$2,$3,$4,1,$5,$6,clock_timestamp(),clock_timestamp(),
                 CASE WHEN $6='completed' THEN clock_timestamp() END,$7,$8,0,$9,$10,$11,$12)
         RETURNING jsonb_build_object('id',id,'state',state,'cause',cause,'revision',revision,
             'project_id',project_id,'task_id',task_id,'not_before',details->'not_before',
             'selected_logical_original_bytes',selected_bytes,'summary',summary)",
    )
    .bind(&id)
    .bind(project)
    .bind(task)
    .bind(cause)
    .bind(kind)
    .bind(state)
    .bind(selected)
    .bind(retained)
    .bind(items.len() as i64)
    .bind(items.len() as i64 - pending)
    .bind(details)
    .bind(summary)
    .fetch_one(&mut *db)
    .await?;
    let descriptors = serde_json::to_value(items).map_err(|_| Error::Conflict)?;
    sqlx::query(
        "INSERT INTO checklist.storage_job_items(job_id,section,ordinal,object_id,state,reason,size,sha256,descriptor)
         SELECT $1,'originals',item.ordinal-1,(item.doc->>'object_id')::uuid,
                CASE WHEN item.doc->>'reason' IS NULL THEN 'pending' ELSE 'retained' END,
                item.doc->>'reason',(item.doc->>'size')::bigint,decode(item.doc->>'sha256','hex'),item.doc
         FROM jsonb_array_elements($2::jsonb) WITH ORDINALITY AS item(doc,ordinal)",
    ).bind(&id).bind(descriptors).execute(&mut *db).await?;
    if pending > 0 {
        enqueue_worker(db, project, &id, &not_before).await?;
    }
    Ok(receipt)
}

pub(super) async fn enqueue_worker(
    db: &mut PgConnection,
    project: &str,
    id: &str,
    not_before: &str,
) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO checklist.worker_jobs(id,kind,dedupe_key,project_id,target_id,state,available_at)
         VALUES ($1,'retention_bytes',$2,$3,$2,'ready',$4::text::timestamptz)
         ON CONFLICT (kind,dedupe_key) DO UPDATE SET
            state='ready',available_at=EXCLUDED.available_at,lease_owner=NULL,lease_until=NULL
         WHERE worker_jobs.state IN ('complete','failed','suspended')",
    ).bind(Uuid::new_v4()).bind(id).bind(project).bind(not_before).execute(db).await?;
    Ok(())
}

pub(super) fn summarize(items: &[CleanupTarget]) -> Value {
    let mut pending = (0_i64, 0_i64);
    let mut retained = (0_i64, 0_i64);
    let mut reasons = std::collections::BTreeMap::<&str, (i64, i64)>::new();
    for item in items {
        if let Some(reason) = item.reason.as_deref() {
            retained.0 += 1;
            retained.1 = retained.1.saturating_add(item.size);
            let entry = reasons.entry(reason).or_default();
            entry.0 += 1;
            entry.1 = entry.1.saturating_add(item.size);
        } else {
            pending.0 += 1;
            pending.1 = pending.1.saturating_add(item.size);
        }
    }
    let reasons: serde_json::Map<String, Value> = reasons
        .into_iter()
        .map(|(reason, (count, bytes))| (reason.into(), json!({"count":count,"bytes":bytes})))
        .collect();
    json!({
        "pending_count":pending.0,"pending_bytes":pending.1,
        "retained_count":retained.0,"retained_bytes":retained.1,"retained_reasons":reasons,
        "already_missing_count":0,"already_missing_bytes":0,"removed_count":0,"removed_bytes":0,
        "physical_reclamation":"unmeasured",
    })
}

/// Called from the verified-backup publishing wake. A bounded turn re-arms
/// completed jobs only for newly covered, exact backup-only holds. The item
/// is still checked against all current protection in the byte worker.
pub async fn requeue_backup_waiters(
    store: &Store,
    proof_order: i64,
    limit: u8,
) -> Result<u64, Error> {
    if proof_order <= 0 || !(1..=16).contains(&limit) {
        return Err(Error::InvalidInput);
    }
    let (mut db, _) = store.begin(Lane::Write).await?;
    let rows: Vec<(String,String)> = sqlx::query_as(
        "WITH selected AS (
           SELECT j.id FROM checklist.storage_jobs j
           WHERE (j.kind='ticket_object_delete' OR j.cause='media_round_delete') AND j.state='completed'
             AND COALESCE(j.last_backup_proof_order,0)<$1 AND EXISTS (
                SELECT FROM checklist.storage_job_items i JOIN checklist.backup_objects b
                ON i.object_id=b.object_id AND (i.size,i.sha256)=(b.size,b.sha256)
                JOIN checklist.cleanup_backup_generations g ON g.id=b.backup_id
                WHERE i.job_id=j.id AND i.state='retained' AND i.reason='backup_required'
                  AND g.cleanup_proof_order=$1
             )
           ORDER BY j.updated_at,j.id LIMIT $2 FOR UPDATE OF j SKIP LOCKED
         ), reset AS (
           UPDATE checklist.storage_job_items i SET state='pending',reason=NULL
           FROM selected s,checklist.backup_objects b,checklist.cleanup_backup_generations g
           WHERE i.job_id=s.id AND i.state='retained' AND i.reason='backup_required'
             AND i.object_id=b.object_id AND (i.size,i.sha256)=(b.size,b.sha256)
             AND b.backup_id=g.id AND g.cleanup_proof_order=$1 RETURNING i.job_id,i.size,i.ordinal
         ), pages AS (
           UPDATE checklist.storage_job_descriptor_pages p SET last_backup_proof_order=$1
           WHERE EXISTS(SELECT FROM reset r WHERE p.job_id=r.job_id AND r.ordinal>=p.first_item
                AND r.ordinal < p.first_item+p.item_count)
         ), totals AS (SELECT job_id,count(*) AS items,sum(size) AS bytes FROM reset GROUP BY job_id)
         UPDATE checklist.storage_jobs j SET state='queued',completed_at=NULL,
             updated_at=clock_timestamp(),revision=revision+1,last_backup_proof_order=$1,
             processed_count=processed_count-totals.items,retained_bytes=retained_bytes-totals.bytes,
             summary=summary||jsonb_build_object(
                 'pending_count',COALESCE((summary->>'pending_count')::bigint,0)+totals.items,
                 'pending_bytes',COALESCE((summary->>'pending_bytes')::bigint,0)+totals.bytes,
                 'retained_count',COALESCE((summary->>'retained_count')::bigint,totals.items)-totals.items,
                 'retained_bytes',retained_bytes-totals.bytes,
                 'retained_reasons',COALESCE(summary->'retained_reasons','{}'::jsonb)-'backup_required' ||
                   CASE WHEN COALESCE((summary#>>'{retained_reasons,backup_required,count}')::bigint,0)>totals.items
                        THEN jsonb_build_object('backup_required',jsonb_build_object(
                            'count',(summary#>>'{retained_reasons,backup_required,count}')::bigint-totals.items,
                            'bytes',(summary#>>'{retained_reasons,backup_required,bytes}')::bigint-totals.bytes))
                        ELSE '{}'::jsonb END)
         FROM totals WHERE j.id=totals.job_id RETURNING j.project_id::text,j.id::text",
    ).bind(proof_order).bind(i64::from(limit)).fetch_all(&mut *db).await?;
    for (project, id) in &rows {
        let now: String = sqlx::query_scalar("SELECT clock_timestamp()::text")
            .fetch_one(&mut *db)
            .await?;
        enqueue_worker(&mut db, project, id, &now).await?;
    }
    crate::events::finish_transaction(db, Vec::new(), !rows.is_empty()).await?;
    Ok(rows.len() as u64)
}
