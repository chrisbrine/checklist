use super::{Descriptor, Owned, Plan, history};
use crate::helpers::actor;
use checklist_store_core::Error;
use checklist_store_media_authoring::{Admission, Fault};
use checklist_store_retention_effects::CleanupTarget;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;
use uuid::Uuid;

fn row_ids(rows: &[Owned]) -> Vec<&str> {
    rows.iter().map(|row| row.id.as_str()).collect()
}

async fn finish_row_mutation(
    db: &mut PgConnection,
    affected: u64,
    rows: &[Owned],
) -> Result<(), Fault> {
    if affected != rows.len() as u64 {
        return Err(Error::Conflict.into());
    }
    let payloads: Vec<_> = rows.iter().filter_map(|row| row.payload_id).collect();
    history::discard_unreferenced_payloads(db, &payloads).await
}

/// Keep the typed identities and storage order until every owned media row has
/// dropped its outgoing edges. Immutable evidence is retired, never edited.
pub(super) async fn strip_records(
    db: &mut PgConnection,
    project: &str,
    rows: &[Owned],
) -> Result<(), Fault> {
    let ids = row_ids(rows);
    let shells: Value = sqlx::query_scalar(
        "WITH retired AS (
            DELETE FROM checklist.media_records WHERE project_id=$1 AND id=ANY($2)
            RETURNING id,revision,family,storage_order
         ) SELECT jsonb_agg(to_jsonb(retired)) FROM retired",
    )
    .bind(project)
    .bind(&ids)
    .fetch_one(&mut *db)
    .await?;
    let inserted = sqlx::query(
        "INSERT INTO checklist.media_records(id,project_id,revision,family,storage_order,state,details)
         SELECT id,$1,revision,family,storage_order,'deleting','{}'
         FROM jsonb_to_recordset($2::jsonb) AS shell(id text,revision bigint,family text,storage_order bigint)",
    )
    .bind(project)
    .bind(shells)
    .execute(&mut *db)
    .await?;
    finish_row_mutation(db, inserted.rows_affected(), rows).await
}

pub(super) async fn remove_records(
    db: &mut PgConnection,
    project: &str,
    rows: &[Owned],
) -> Result<(), Fault> {
    let ids = row_ids(rows);
    sqlx::query("DELETE FROM checklist.object_references
        WHERE project_id=$1 AND ref_id=ANY($2) AND ref_kind IN ('media_item_target','media_intake_row','media_candidate')")
        .bind(project).bind(&ids).execute(&mut *db).await?;
    let changed =
        sqlx::query("DELETE FROM checklist.media_records WHERE project_id=$1 AND id=ANY($2)")
            .bind(project)
            .bind(&ids)
            .execute(&mut *db)
            .await?;
    finish_row_mutation(db, changed.rows_affected(), rows).await
}

pub(super) async fn tombstone(
    db: &mut PgConnection,
    project: &str,
    id: &str,
) -> Result<(), Fault> {
    let payload: Option<Uuid> = sqlx::query_scalar(
        "SELECT payload_id FROM checklist.media_records WHERE project_id=$1 AND id=$2 AND family='media_round'",
    )
    .bind(project)
    .bind(id)
    .fetch_one(&mut *db)
    .await?;
    sqlx::query("UPDATE checklist.media_records SET state='tombstone',revision=1,type_id=NULL,round_id=NULL,
        item_id=NULL,task_id=NULL,origin=NULL,owner_proof_id=NULL,authored_at=NULL,details='{}',payload_id=NULL
        WHERE project_id=$1 AND id=$2 AND family='media_round'")
        .bind(project).bind(id).execute(&mut *db).await?;
    if let Some(payload) = payload {
        history::discard_unreferenced_payloads(db, &[payload]).await?;
    }
    Ok(())
}

pub(super) fn metadata(
    project: &str,
    auth: &Admission,
    args: &Value,
    plan: &Plan,
    receipt: &str,
    elapsed: f64,
) -> Value {
    let id = &plan.round_id;
    let mut counts = BTreeMap::new();
    for record in &plan.owned {
        *counts.entry(record.family.as_str()).or_insert(0u64) += 1;
    }
    let mut meta = actor(auth);
    for record in &plan.capture.records {
        *counts.entry(record.record_type()).or_insert(0u64) += 1;
    }
    for _ in plan
        .capture
        .attachments
        .iter()
        .filter(|row| row.task_id.is_none() && !row.borrowed)
    {
        *counts.entry("attachment").or_insert(0u64) += 1;
    }
    meta["deleted"] = json!(true);
    meta["project_id"] = json!(project);
    meta["round_id"] = json!(id);
    meta["reason"] = json!(args["reason"].as_str().unwrap_or("").trim());
    meta["byte_deletion_receipt_id"] = json!(receipt);
    meta["counts"] = json!(counts);
    meta["preparation_seconds"] = json!(elapsed);
    meta["preparation_timings"] = json!({
        "graph_seconds":plan.graph_seconds,"references_seconds":plan.references_seconds,
        "cleanup_seconds":plan.cleanup_seconds,"history_seconds":plan.history_seconds
    });
    meta
}

pub(super) async fn start_cleanup(
    db: &mut PgConnection,
    project: &str,
    receipt: &str,
) -> Result<(), Fault> {
    sqlx::query(
        "INSERT INTO checklist.worker_jobs(id,kind,dedupe_key,project_id,target_id,state,available_at)
         VALUES($1,'retention_bytes',$2,$3,$2,'ready',clock_timestamp())",
    )
    .bind(Uuid::new_v4())
    .bind(receipt)
    .bind(project)
    .execute(db)
    .await?;
    Ok(())
}

pub(super) fn runnable(reason: Option<&str>) -> bool {
    matches!(reason, None | Some("backup_required" | "reader_hold"))
}

pub(super) fn status(reason: &str) -> &'static str {
    if runnable(Some(reason)) || reason == "pending_cleanup" {
        "held"
    } else {
        "kept"
    }
}

pub(super) fn cleanup_state(count: usize, pending: usize, state: &str) -> &'static str {
    if state == "queued" || state == "running" || (pending > 0 && count > 0) {
        "pending"
    } else {
        "completed"
    }
}

pub(super) fn projection(representation: &str, status: &str, reason: &str) -> Value {
    json!({"representation":representation,"status":status,"reason":reason,"reasons":[reason]})
}

pub(super) async fn store_items(
    db: &mut PgConnection,
    project: &str,
    id: &str,
    generation: &str,
    offset: i64,
    items: &[Descriptor],
) -> Result<(), Fault> {
    sqlx::query("INSERT INTO checklist.storage_job_descriptor_pages(project_id,job_id,page_id,page_generation,first_item,item_count)
            VALUES($1,$2,$3,$4,$5,$6)")
            .bind(project).bind(id).bind(Uuid::new_v4().to_string()).bind(generation).bind(offset)
            .bind(items.len() as i32).execute(&mut *db).await?;
    let documents = items
        .iter()
        .map(|object| {
            let descriptor = CleanupTarget {
                object_id: object.object_id,
                revision: object.revision,
                size: object.size,
                sha256: object.sha256.clone(),
                kind: object.kind.clone(),
                attachment_id: None,
                attachment_revision: None,
                reason: object.reason.clone(),
            };
            let mut row = serde_json::to_value(descriptor).expect("serializable descriptor");
            row["representation"] = json!(object.representation);
            row["initial_reason"] = json!(object.reason);
            row["pending"] = json!(runnable(object.reason.as_deref()));
            row
        })
        .collect::<Vec<_>>();
    sqlx::query(
        "INSERT INTO checklist.storage_job_items(job_id,section,ordinal,object_id,state,reason,size,sha256,descriptor)
         SELECT $1,'files',$3+ordinal-1,(doc->>'object_id')::uuid,
            CASE WHEN (doc->>'pending')::boolean THEN 'pending' ELSE 'retained' END,
            doc->>'reason',(doc->>'size')::bigint,decode(doc->>'sha256','hex'),doc
         FROM jsonb_array_elements($2::jsonb) WITH ORDINALITY AS item(doc,ordinal)",
    )
    .bind(id)
    .bind(json!(documents))
    .bind(offset)
    .execute(&mut *db)
    .await?;
    Ok(())
}
