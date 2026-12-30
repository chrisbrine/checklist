use super::{cleanup_state, lock_graph, projection};
use crate::helpers::{open_cursor, page_limit, rule, seal_cursor};
use checklist_domain::media_decisions::entity;
use checklist_store_core::Error;
use checklist_store_media_authoring::{Admission, Fault};
use checklist_store_retention_effects::CleanupTarget;
use ring::aead;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

fn check_job_state(
    project: &str,
    round: &str,
    state: &str,
    meta: &Value,
) -> Result<Option<Value>, Fault> {
    match state {
        "deleting" => Ok(Some(json!({
            "deleted": false, "deletion_state": "deleting", "project_id": project, "round_id": round,
            "removed_records": meta["removed_records"], "total_records": meta["total_records"],
            "expected_revision": meta["expected_revision"]
        }))),
        "preparing" => Err(rule("NOT_FOUND")),
        "retired" => Err(Error::ResultExpired.into()),
        _ => Ok(None),
    }
}

type DeletionJobRow = (String, String, i64, i64, Value, Option<String>);

async fn load_deletion_job(
    db: &mut PgConnection,
    project: &str,
    round: &str,
) -> Result<DeletionJobRow, Fault> {
    sqlx::query_as(
        "SELECT j.id::text,j.state,j.revision::bigint,COALESCE(j.item_count,0),j.details::jsonb,
                j.descriptor_page_generation::text
         FROM checklist.storage_jobs j WHERE j.project_id=$1 AND j.media_round_id=$2
           AND j.cause='media_round_delete' ORDER BY j.storage_order DESC LIMIT 1",
    )
    .bind(project)
    .bind(round)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| rule("NOT_FOUND"))
}

async fn deletion_page_scope(
    db: &mut PgConnection,
    auth: &Admission,
    (project, round, receipt): (&str, &str, &str),
    (revision, generation): (i64, Option<&str>),
) -> Result<Value, Fault> {
    let epoch: i64 = sqlx::query_scalar(
        "SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$1",
    )
    .bind(project)
    .fetch_one(db)
    .await?;
    Ok(json!(["round-deletion", auth.binding, project, round, receipt, revision, generation, epoch]))
}

async fn populate_deletion_page(
    db: &mut PgConnection,
    (receipt, state, count): (&str, &str, i64),
    (args, scope, key): (&Value, &Value, &aead::LessSafeKey),
    meta: &mut Value,
) -> Result<(), Fault> {
    let limit = page_limit(args, 200)?;
    let from = open_cursor(key, scope, args, 0)?;
    let (out, offset) = file_page(db, receipt, count, from, limit).await?;
    fill_kept_attachments(db, receipt, meta).await?;
    meta["cleanup_state"] = json!(cleanup_state(count.max(0) as usize, 0, state));
    meta["files"] = json!(out);
    meta["has_more"] = json!(offset < count);
    if offset < count {
        meta["next_cursor"] = json!(seal_cursor(key, scope, offset)?);
    }
    Ok(())
}

pub async fn read(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
    key: &aead::LessSafeKey,
) -> Result<Value, Fault> {
    let round = entity(&args["round_id"]).map_err(rule)?;
    let (receipt, state, revision, count, mut meta, generation) =
        load_deletion_job(db, project, round).await?;
    if let Some(deleting) = check_job_state(project, round, &state, &meta)? {
        return Ok(deleting);
    }
    validate_pages(db, project, &receipt, generation.as_deref(), count).await?;
    let scope = deletion_page_scope(
        db,
        auth,
        (project, round, &receipt),
        (revision, generation.as_deref()),
    )
    .await?;
    populate_deletion_page(db, (&receipt, &state, count), (args, &scope, key), &mut meta).await?;
    Ok(meta)
}

async fn validate_pages(
    db: &mut PgConnection,
    project: &str,
    receipt: &str,
    generation: Option<&str>,
    count: i64,
) -> Result<(), Fault> {
    if let Some(generation) = generation {
        let valid: bool = sqlx::query_scalar(
            "SELECT COALESCE(bool_and(first_item=previous_end),false) AND COALESCE(max(page_end),0)=$4
             FROM (SELECT first_item,first_item+item_count AS page_end,
                    lag(first_item+item_count,1,0) OVER(ORDER BY first_item) AS previous_end
                   FROM checklist.storage_job_descriptor_pages
                   WHERE project_id=$1 AND job_id=$2 AND page_generation=$3) pages",
        ).bind(project).bind(receipt).bind(generation).bind(count).fetch_one(&mut *db).await?;
        if !valid {
            return Err(rule("CANONICAL_RECORD_INVALID"));
        }
    }
    Ok(())
}

async fn file_page(
    db: &mut PgConnection,
    receipt: &str,
    count: i64,
    from: i64,
    limit: i64,
) -> Result<(Vec<Value>, i64), Fault> {
    let rows: Vec<(i64, Option<String>, Option<String>, Value)> = sqlx::query_as(
        "SELECT ordinal,state,reason,descriptor::jsonb FROM checklist.storage_job_items
         WHERE job_id=$1 AND section='files' AND ordinal>=$2 ORDER BY ordinal LIMIT $3",
    )
    .bind(receipt)
    .bind(from)
    .bind(limit)
    .fetch_all(&mut *db)
    .await?;
    let mut out = Vec::new();
    let mut offset = from;
    for (ordinal, item_state, reason, row) in rows {
        if ordinal != offset {
            return Err(rule("CANONICAL_RECORD_INVALID"));
        }
        offset += 1;
        let (status, reason) = match item_state.as_deref() {
            Some("moved" | "trashed") => ("moved", "moved_to_trash"),
            Some("retained" | "kept") => ("kept", reason.as_deref().unwrap_or("kept")),
            _ => ("held", reason.as_deref().unwrap_or("pending_cleanup")),
        };
        out.push(projection(
            row["representation"].as_str().unwrap_or("original"),
            status,
            reason,
        ));
    }
    if offset != count.min(from + limit) {
        return Err(rule("CANONICAL_RECORD_INVALID"));
    }
    Ok((out, offset))
}

/// Final exact recheck for the retention worker. The caller must retain these
/// locks until exact backup/Trash proof and removal admission have committed.
pub async fn recheck_round_item(
    db: &mut PgConnection,
    project: &str,
    receipt: &str,
    object: Uuid,
    own_intent: Option<Uuid>,
) -> Result<CleanupTarget, Error> {
    lock_graph(db, project).await?;
    let descriptor: Value = sqlx::query_scalar(
        "SELECT i.descriptor::jsonb FROM checklist.storage_jobs j
         JOIN checklist.media_records r ON (r.project_id,r.id,r.family)=(j.project_id,j.media_round_id,'media_round')
         JOIN checklist.storage_job_items i ON i.job_id=j.id
         JOIN checklist.objects o ON o.id=i.object_id AND o.project_id=j.project_id
         WHERE j.project_id=$1 AND j.id=$2 AND j.cause='media_round_delete'
           AND j.state IN ('queued','running') AND r.state='tombstone' AND i.section='files' AND i.state='pending'
           AND i.object_id=$3 AND o.bucket_role='managed' AND o.state IN ('available','trash_pending')
           AND o.ticket_id IS NULL AND NOT o.hold
           AND o.revision=(i.descriptor->>'revision')::bigint AND o.size=i.size AND o.sha256=i.sha256
           AND o.kind=i.descriptor->>'kind'
           AND NOT checklist.clear_object_reference_active(o)
           AND NOT checklist.clear_object_reference_retained(o)
           AND NOT EXISTS(SELECT FROM checklist.storage_holds h WHERE h.object_id=o.id
                AND h.state='active' AND (h.expires_at IS NULL OR h.expires_at>statement_timestamp()))
           AND NOT EXISTS(SELECT FROM checklist.object_removal_intents d WHERE d.object_id=o.id
                AND d.state IN ('copying','verified','admitted') AND d.id IS DISTINCT FROM $4)
         FOR UPDATE OF j,i,o",
    ).bind(project).bind(receipt).bind(object).bind(own_intent).fetch_optional(db).await?
        .ok_or(Error::RetentionUnproved)?;
    let mut target: CleanupTarget =
        serde_json::from_value(descriptor).map_err(|_| Error::RetentionUnproved)?;
    target.reason = None;
    Ok(target)
}

async fn fill_kept_attachments(
    db: &mut PgConnection,
    receipt: &str,
    meta: &mut Value,
) -> Result<(), Fault> {
    if meta["kept_attachments"].is_null() {
        meta["kept_attachments"] = json!(
            sqlx::query_scalar::<_, Value>(
                "SELECT descriptor::jsonb FROM checklist.storage_job_items
             WHERE job_id=$1 AND section='kept_attachments' ORDER BY ordinal",
            )
            .bind(receipt)
            .fetch_all(&mut *db)
            .await?
        );
    }
    Ok(())
}
