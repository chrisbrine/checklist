//! Durable pass audit and cursor-bounded reads of exact byte-job outcomes.

use super::digest;
use checklist_domain::identity::Digest;
use checklist_store_core::Error;
use checklist_store_projects::Fault;
use futures_util::TryStreamExt;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

const PAGE_BYTES: usize = 220 * 1024;

pub async fn record(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    action: &str,
    result: &Value,
) -> Result<(), Fault> {
    let fingerprint = digest(&(task, action, result))?;
    let latest: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT id::text,details->>'fingerprint' FROM checklist.storage_jobs
         WHERE project_id=$1 AND task_id=$2 AND kind='ticket_cleanup_pass'
         ORDER BY storage_order DESC LIMIT 1",
    )
    .bind(project)
    .bind(task)
    .fetch_optional(&mut *db)
    .await?;
    let same = latest
        .as_ref()
        .is_some_and(|(_, hash)| hash.as_deref() == Some(&fingerprint));
    let id = if same {
        latest.ok_or(Error::Conflict)?.0
    } else {
        create_receipt(db, project, task, action, result, &fingerprint).await?
    };
    let state = match action {
        "keep" => "refused",
        "defer" => "deferred",
        _ => "admitted",
    };
    let planning = json!({"state":state,
        "admitted_count":i32::from(state=="admitted"),"refused_count":i32::from(state!="admitted"),
        "limits":[],"receipt_written":!same,"receipt_id":id,"result_fingerprint":fingerprint});
    sqlx::query(
        "INSERT INTO checklist.project_cleanup_heads AS p(project_id,first_receipt_id,planning)
         VALUES($1,$2,$3::jsonb||jsonb_build_object('checked_at',clock_timestamp()))
         ON CONFLICT(project_id) DO UPDATE SET
            first_receipt_id=COALESCE(p.first_receipt_id,EXCLUDED.first_receipt_id),
            planning=EXCLUDED.planning",
    )
    .bind(project)
    .bind(id)
    .bind(planning)
    .execute(db)
    .await?;
    Ok(())
}

pub struct Page<'a> {
    pub args: &'a Value,
    pub project: &'a str,
    pub scope: Value,
    pub key: &'a [u8; 32],
}

pub async fn read(db: &mut PgConnection, request: Page<'_>) -> Result<Value, Error> {
    let args = request.args;
    let project = request.project;
    let receipt = args["receipt_id"].as_str();
    let section = args["section"].as_str().unwrap_or("items");
    let limit = args["limit"].as_i64().unwrap_or(50);
    let (first, planning, now): (Option<String>, Value, i64) = sqlx::query_as(
        "SELECT h.first_receipt_id::text,COALESCE(h.planning::jsonb,'{}'::jsonb),
                extract(epoch from statement_timestamp())::bigint
         FROM checklist.projects p LEFT JOIN checklist.project_cleanup_heads h ON h.project_id=p.id
         WHERE p.id=$1",
    )
    .bind(project)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::NotFound)?;
    let (watermark, snapshot) = receipt_snapshot(db, project, receipt).await?;
    let binding = Digest::canonical(&(
        "ticket_cleanup_receipts:v1",
        &request.scope,
        project,
        receipt,
        section,
        limit,
        &watermark,
    ))
    .map_err(Error::from)?
    .to_string();
    let offset = args["cursor"]
        .as_str()
        .map(|cursor| checklist_store_core::cursors::open_page(cursor, &binding, now, request.key))
        .transpose()?
        .unwrap_or(0);
    let (entries, more) = read_entries(db, project, receipt, section, offset, limit).await?;
    let cursor = more
        .then(|| {
            checklist_store_core::cursors::seal_page(
                offset + entries.len() as i64,
                &binding,
                now,
                request.key,
            )
        })
        .transpose()?;
    let mut result = json!({"first_pass_receipt_id":first,"maintenance":{"planning":planning},
        "has_more":more,"next_cursor":cursor});
    if receipt.is_none() {
        result["receipts"] = json!(entries);
    } else {
        result["receipt"] = snapshot;
        result[section] = json!(entries);
    }
    Ok(result)
}

async fn receipt_snapshot(
    db: &mut PgConnection,
    project: &str,
    receipt: Option<&str>,
) -> Result<(Value, Value), Error> {
    if let Some(id) = receipt {
        let current = summary(db, project, id).await?;
        Ok((current["revision"].clone(), current))
    } else {
        let newest: Option<i64> = sqlx::query_scalar(
            "SELECT storage_order FROM checklist.storage_jobs WHERE project_id=$1 AND kind='ticket_cleanup_pass'
             ORDER BY storage_order DESC LIMIT 1",
        ).bind(project).fetch_optional(&mut *db).await?;
        Ok((json!(newest), Value::Null))
    }
}

async fn summary(db: &mut PgConnection, project: &str, id: &str) -> Result<Value, Error> {
    sqlx::query_scalar(
        "SELECT j.summary||jsonb_build_object('id',j.id,'created_at',j.created_at,'cause',j.cause,
             'selected_bytes',j.selected_bytes,'item_count',j.item_count,'revision',jsonb_build_array(j.revision,b.revision),
             'summary',COALESCE(b.summary,'{}'::jsonb),'bytes_state',b.state)
         FROM checklist.storage_jobs j LEFT JOIN checklist.storage_job_items i ON i.job_id=j.id AND i.section='items'
         LEFT JOIN checklist.storage_jobs b ON b.project_id=j.project_id AND b.id=i.descriptor->>'byte_deletion_receipt_id'
         WHERE j.project_id=$1 AND j.id=$2 AND j.kind='ticket_cleanup_pass'
         ORDER BY i.ordinal LIMIT 1",
    ).bind(project).bind(id).fetch_optional(db).await?.ok_or(Error::NotFound)
}

const LIST: &str =
    "SELECT j.summary||jsonb_build_object('id',j.id,'created_at',j.created_at,'cause',j.cause,
         'selected_bytes',j.selected_bytes,'item_count',j.item_count,
         'summary',COALESCE(b.summary,'{}'::jsonb),'bytes_state',b.state)
     FROM checklist.storage_jobs j
     LEFT JOIN checklist.storage_job_items i ON i.job_id=j.id AND i.section='items' AND i.ordinal=0
     LEFT JOIN checklist.storage_jobs b ON b.project_id=j.project_id AND b.id=i.descriptor->>'byte_deletion_receipt_id'
     WHERE j.project_id=$1 AND $2::text IS NULL AND j.kind='ticket_cleanup_pass'
     ORDER BY j.storage_order DESC OFFSET $3 LIMIT $4";

const ITEMS: &str =
    "SELECT i.descriptor||jsonb_build_object('byte_deletion',CASE WHEN b.id IS NOT NULL
         THEN jsonb_build_object('id',b.id,'state',b.state,'summary',b.summary) END)
     FROM checklist.storage_jobs j JOIN checklist.storage_job_items i ON i.job_id=j.id AND i.section='items'
     LEFT JOIN checklist.storage_jobs b ON b.project_id=j.project_id AND b.id=i.descriptor->>'byte_deletion_receipt_id'
     WHERE j.project_id=$1 AND j.id=$2 AND j.kind='ticket_cleanup_pass'
     ORDER BY i.ordinal OFFSET $3 LIMIT $4";

const OBJECTS: &str =
    "SELECT jsonb_build_object('byte_deletion_receipt_id',b.id,'item_index',i.ordinal,
        'object_index',o.ordinal,'object',o.descriptor||jsonb_build_object('state',o.state,'reason',o.reason))
     FROM checklist.storage_jobs j JOIN checklist.storage_job_items i ON i.job_id=j.id AND i.section='items'
     JOIN checklist.storage_jobs b ON b.project_id=j.project_id AND b.id=i.descriptor->>'byte_deletion_receipt_id'
     JOIN checklist.storage_job_items o ON o.job_id=b.id
     WHERE j.project_id=$1 AND j.id=$2 AND j.kind='ticket_cleanup_pass'
     ORDER BY i.ordinal,o.ordinal OFFSET $3 LIMIT $4";

const CACHE: &str = "SELECT i.descriptor FROM checklist.storage_jobs j
      JOIN checklist.storage_job_items i ON i.job_id=j.id AND i.section='source_build_cache'
     WHERE j.project_id=$1 AND j.id=$2 AND j.kind='ticket_cleanup_pass'
     ORDER BY i.ordinal OFFSET $3 LIMIT $4";

async fn create_receipt(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    action: &str,
    result: &Value,
    fingerprint: &str,
) -> Result<String, Fault> {
    let id = Uuid::new_v4().to_string();
    let byte_job = if action == "purge" {
        &result["byte_deletion"]
    } else {
        result
    };
    let selected = byte_job["selected_logical_original_bytes"]
        .as_i64()
        .unwrap_or(0);
    let item = json!({"task_id":task,"action":action,"reason":result["reason"],
            "byte_deletion_receipt_id":byte_job["id"]});
    let settings = super::closed_policy(db, project).await?;
    let summary = json!({"action_counts":{(action):1},"reason_counts":{},
            "source_build_cache_count":0,"settings":settings});
    checklist_store_core::lock_record_order(db).await?;
    sqlx::query(
        "INSERT INTO checklist.storage_jobs
             (id,project_id,task_id,cause,revision,kind,state,created_at,updated_at,completed_at,
              selected_bytes,item_count,processed_count,details,summary)
             VALUES($1,$2,$3,'automatic',1,'ticket_cleanup_pass','completed',clock_timestamp(),
               clock_timestamp(),clock_timestamp(),$4,1,1,$5,$6)",
    )
    .bind(&id)
    .bind(project)
    .bind(task)
    .bind(selected)
    .bind(json!({"fingerprint":fingerprint}))
    .bind(summary)
    .execute(&mut *db)
    .await?;
    sqlx::query(
        "INSERT INTO checklist.storage_job_items(job_id,section,ordinal,state,descriptor)
             VALUES($1,'items',0,'recorded',$2)",
    )
    .bind(&id)
    .bind(item)
    .execute(&mut *db)
    .await?;
    Ok(id)
}

async fn read_entries(
    db: &mut PgConnection,
    project: &str,
    receipt: Option<&str>,
    section: &str,
    offset: i64,
    limit: i64,
) -> Result<(Vec<Value>, bool), Error> {
    let sql = match (receipt, section) {
        (None, _) => LIST,
        (Some(_), "items") => ITEMS,
        (Some(_), "objects") => OBJECTS,
        _ => CACHE,
    };
    let mut rows = sqlx::query_scalar::<_, Value>(sql)
        .bind(project)
        .bind(receipt)
        .bind(offset)
        .bind(limit + 1)
        .fetch(&mut *db);
    let mut entries = Vec::new();
    let mut size = 2;
    let mut more = false;
    while let Some(entry) = rows.try_next().await? {
        let charge = serde_json::to_vec(&entry)
            .map_err(|_| Error::Conflict)?
            .len()
            + 1;
        if charge + 2 > PAGE_BYTES {
            return Err(Error::InvalidInput);
        }
        if entries.len() as i64 >= limit || size + charge > PAGE_BYTES {
            more = true;
            break;
        }
        size += charge;
        entries.push(entry);
    }
    Ok((entries, more))
}
