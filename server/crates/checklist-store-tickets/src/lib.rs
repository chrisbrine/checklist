//! Ticket records and prerequisite projections over an admitted connection.

pub mod compact;
pub mod coordination;
mod narrow;
mod projection;
mod relations;

use checklist_store_core::Error;
use checklist_store_projects::Fault;
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::HashMap;

pub use narrow::projected_many;
pub use projection::{ProjectionFields, SourceFilter, external_sources_facet, external_sources_many, filter_tasks_by_source, project_many};
pub use relations::{prerequisites, prerequisites_many, relation_list};

macro_rules! sql_ticket_select { () => { "SELECT t.details || jsonb_strip_nulls(jsonb_build_object(
    'id',t.id,'project_id',t.project_id,'key',t.key,'epic_id',t.epic_id,'status_id',t.status_id,'title',t.title,
    'brief',t.brief,'kind',t.kind,'readiness',t.readiness,'priority',t.priority,'order',t.sort_order,
    'revision',t.revision,'archived',t.archived,'trashed',t.trashed,'created_at',t.created_at,
    'updated_at',t.updated_at,'active_attempt_id',t.active_attempt_id,'current_manifest_id',t.current_manifest_id,
    'status_name',s.name,'status_category',s.category,'status',s.name,
    'status_reason',CASE WHEN t.status_reason IS NOT NULL
      AND (CASE WHEN (t.status_reason->'has_to_status_id')='true'::jsonb
                THEN t.status_reason->>'to_status_id'=t.status_id
                WHEN t.status_reason->>'kind'='work_released'
                THEN s.category IN ('queued','review') ELSE true END)
      THEN jsonb_build_object('text',t.status_reason->>'text','actor',t.status_reason->>'actor',
          'actor_display',COALESCE(t.status_reason->>'actor_display',
              CASE WHEN (t.status_reason->'owner_proof')='true'::jsonb THEN 'You' ELSE 'Agent' END),
          'at',t.status_reason->'at') END))
    || CASE WHEN t.purged THEN '{\"purged\":true}'::jsonb ELSE '{}'::jsonb END
    FROM checklist.tickets t LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id" }; }

pub async fn raw(db: &mut PgConnection, p: &str, task: &str) -> Result<Value, Error> {
    sqlx::query_scalar(concat!(
        sql_ticket_select!(),
        " WHERE t.project_id=$1 AND t.id=$2"
    ))
    .bind(p)
    .bind(task)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound)
}

pub async fn raw_many(
    db: &mut PgConnection,
    p: &str,
    tasks: &[&str],
) -> Result<HashMap<String, Value>, Error> {
    if tasks.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<Value> = sqlx::query_scalar(concat!(
        sql_ticket_select!(),
        " WHERE t.project_id=$1 AND t.id=ANY($2::text[])"
    ))
    .bind(p)
    .bind(tasks)
    .fetch_all(db)
    .await?;
    narrow::by_id(rows, tasks)
}

pub async fn get(db: &mut PgConnection, p: &str, id_or_key: &str) -> Result<Value, Error> {
    let task = task_ref(db, p, id_or_key).await?;
    projection(db, p, task).await
}

/// A ticket ID or key that every ticket reference, task_get included, accepts:
/// 1 to 512 UTF-8 bytes without control characters. task_create keys use it too.
pub(crate) fn ticket_ref_valid(id_or_key: &str) -> bool {
    checklist_domain::identity::identifier_valid(id_or_key)
}

pub async fn task_ref(db: &mut PgConnection, p: &str, id_or_key: &str) -> Result<Value, Error> {
    if !ticket_ref_valid(id_or_key) {
        return Err(Error::InvalidInput);
    }
    let mut rows: Vec<Value> = sqlx::query_scalar(concat!(
        sql_ticket_select!(),
        " WHERE t.project_id=$1
        AND (t.id=$2 OR t.key=$2) ORDER BY (t.id=$2) DESC LIMIT 2"
    ))
    .bind(p)
    .bind(id_or_key)
    .fetch_all(db)
    .await?;
    if rows.len() > 1 && rows[0]["id"] != id_or_key {
        return Err(Error::Conflict);
    }
    if rows.is_empty() {
        return Err(Error::NotFound);
    }
    Ok(rows.remove(0))
}

pub fn queue_eligible(task: &Value) -> bool {
    task["disposition"] != "superseded"
        && task["archived"] != true
        && task["trashed"] != true
        && task["purged"] != true
        && !has_work(task)
}

pub fn has_work(task: &Value) -> bool {
    !task["active_attempt_id"].is_null() || !task["active_verification_request_id"].is_null()
}

async fn bump_revision(db: &mut PgConnection, p: &str, task: &str) -> Result<i64, Error> {
    Ok(sqlx::query_scalar(
        "UPDATE checklist.tickets SET revision=revision+1,updated_at=statement_timestamp()
        WHERE project_id=$1 AND id=$2 RETURNING revision::bigint",
    )
    .bind(p)
    .bind(task)
    .fetch_one(db)
    .await?)
}

pub async fn retirement_safe(db: &mut PgConnection, p: &str, task: &Value) -> Result<(), Fault> {
    let id = task["id"].as_str().ok_or(Error::Conflict)?;
    let found: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM checklist.attempts
        WHERE project_id=$1 AND task_id=$2 AND state='active') OR EXISTS(SELECT 1 FROM checklist.review_requests
        WHERE project_id=$1 AND task_id=$2 AND state IN ('claimed','active','human_pending'))")
        .bind(p).bind(id).fetch_one(&mut *db).await?;
    if found || has_work(task) {
        return Err(Fault::code("CLAIM_CONFLICT"));
    }
    if task["purged"] == true {
        return Err(Fault::code("NOT_FOUND"));
    }
    let source_active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.workflow_records
         WHERE (project_id=$1 OR project_id IS NULL) AND family='source_execution'
           AND COALESCE(task_id,details->>'task_id')=$2
           AND (COALESCE(state,details->>'state') IN ('queued','running','interrupted')
                OR details->'process_stop_unverified'='true'::jsonb))",
    )
    .bind(p)
    .bind(id)
    .fetch_one(db)
    .await?;
    if source_active {
        return Err(Fault::code("SOURCE_EXECUTION_ACTIVE"));
    }
    Ok(())
}

pub async fn projection(db: &mut PgConnection, p: &str, task: Value) -> Result<Value, Error> {
    project_many(db, p, vec![task], ProjectionFields::ALL)
        .await?
        .into_iter()
        .next()
        .ok_or(Error::Conflict)
}

pub mod mutations;
