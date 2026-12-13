//! Ticket records and prerequisite projections over an admitted connection.

mod relations;

use checklist_domain::tickets::pickup_eligible;
use checklist_store_core::Error;
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub use relations::{prerequisites, relation_list};

macro_rules! sql_ticket_select { () => { "SELECT t.details || jsonb_strip_nulls(jsonb_build_object(
    'id',t.id,'project_id',t.project_id,'key',t.key,'epic_id',t.epic_id,'status_id',t.status_id,'title',t.title,
    'brief',t.brief,'kind',t.kind,'readiness',t.readiness,'priority',t.priority,'order',t.sort_order,
    'revision',t.revision,'archived',t.archived,'trashed',t.trashed,'created_at',t.created_at,
    'updated_at',t.updated_at,'active_attempt_id',t.active_attempt_id,'current_manifest_id',t.current_manifest_id,
    'status_name',s.name,'status_category',s.category,'status',s.name))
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
    !task["active_attempt_id"].is_null() || task.get("active_verification_request_id").is_some()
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

pub async fn projection(db: &mut PgConnection, p: &str, mut task: Value) -> Result<Value, Error> {
    let id = task["id"].as_str().ok_or(Error::Conflict)?.to_owned();
    let tags = read_tags(db, p, &id).await?;
    if task.get("tag_ids").is_none() {
        task["tag_ids"] = json!(tags.iter().map(|tag| &tag["id"]).collect::<Vec<_>>());
    }
    let prerequisites = prerequisites(db, p, &id).await?;
    let blockers: Vec<_> = prerequisites
        .iter()
        .filter(|edge| edge["required"] == true && edge["satisfied"] != true)
        .cloned()
        .collect();
    let blocked = !blockers.is_empty();
    let queue = queue_eligible(&task);
    let ready = task["readiness"].as_str().unwrap_or("draft");
    let category = task["status_category"].as_str().unwrap_or("unknown");
    let pickup = pickup_eligible(queue, ready, category, blocked);
    let effective = if ready == "ready" && blocked {
        "blocked"
    } else {
        ready
    }
    .to_owned();
    let active = !task["active_attempt_id"].is_null()
        || category == "active"
        || triage_requires_attention(db, p, &id).await?;
    let canonical = relations::canonical(db, p, &id, &task).await?;
    task["needs_epic"] =
        json!(task["purged"] != true && task["epic_id"].as_str().is_none_or(str::is_empty));
    task["active_attention"] = json!(active);
    task["queue_eligible"] = json!(queue);
    task["pickup_eligible"] = json!(pickup);
    task["effective_readiness"] = json!(effective);
    task["body"] = task["brief"].clone();
    if let Some(plan) = task.get("planned_assignee") {
        task["assignee"] = plan.clone();
    }
    task["tags"] = json!(tags);
    project_prerequisites(&mut task, prerequisites, blockers, blocked);
    task["canonical_task_id"] = json!(canonical);
    if let Some(reason) = status_reason(db, p, &id, &task).await? {
        task["status_reason"] = reason;
    }
    Ok(task)
}

async fn read_tags(db: &mut PgConnection, p: &str, id: &str) -> Result<Vec<Value>, Error> {
    let tags: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(g)-'storage_order' FROM checklist.ticket_tags link
        JOIN checklist.tags g ON g.project_id=link.project_id AND g.id=link.tag_id
        WHERE link.project_id=$1 AND link.ticket_id=$2 ORDER BY g.storage_order LIMIT 1001",
    )
    .bind(p)
    .bind(id)
    .fetch_all(db)
    .await?;
    if tags.len() > 1000 {
        return Err(Error::Conflict);
    }
    Ok(tags)
}

async fn triage_requires_attention(
    db: &mut PgConnection,
    p: &str,
    id: &str,
) -> Result<bool, Error> {
    Ok(sqlx::query_scalar::<_,bool>("SELECT EXISTS(
            SELECT 1 FROM checklist.triage_memberships m JOIN checklist.triages g ON g.project_id=m.project_id AND g.id=m.triage_id
            WHERE m.project_id=$1 AND m.task_id=$2 AND m.exited_at IS NULL AND NOT g.archived AND (
                EXISTS(SELECT 1 FROM checklist.triage_orchestrations o WHERE o.project_id=g.project_id
                    AND o.triage_id=g.id AND o.ended_at IS NULL AND o.state='active')
                OR EXISTS(SELECT 1 FROM checklist.triage_memberships n JOIN checklist.tickets t
                    ON t.project_id=n.project_id AND t.id=n.task_id LEFT JOIN checklist.statuses s
                    ON s.project_id=t.project_id AND s.id=t.status_id WHERE n.project_id=g.project_id
                    AND n.triage_id=g.id AND n.exited_at IS NULL AND (t.active_attempt_id IS NOT NULL OR s.category='active'))))")
            .bind(p).bind(id).fetch_one(db).await?)
}

fn project_prerequisites(
    task: &mut Value,
    prerequisites: Vec<Value>,
    blockers: Vec<Value>,
    blocked: bool,
) {
    task["prerequisite_ids"] = json!(
        prerequisites
            .iter()
            .filter_map(|edge| edge["task_id"].as_str())
            .collect::<Vec<_>>()
    );
    task["required_prerequisite_ids"] = json!(
        prerequisites
            .iter()
            .filter(|edge| edge["required"] == true)
            .filter_map(|edge| edge["task_id"].as_str())
            .collect::<Vec<_>>()
    );
    task["prerequisites_satisfied"] = json!(!blocked);
    if blocked {
        task["blocked_reason"] = json!(
            blockers
                .iter()
                .filter_map(|row| row["reason"].as_str())
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
    task["prerequisites"] = json!(prerequisites);
    task["prerequisite_blockers"] = json!(blockers);
}

async fn status_reason(
    db: &mut PgConnection,
    p: &str,
    task: &str,
    value: &Value,
) -> Result<Option<Value>, Error> {
    // Only the latest status boundary can supply a current explanation.
    Ok(sqlx::query_scalar("SELECT jsonb_build_object('text',e.payload->>'reason','actor',e.actor,
        'actor_display',COALESCE(e.payload->>'actor_display',CASE WHEN e.owner_proof_id IS NOT NULL THEN 'You' ELSE 'Agent' END),
        'at',e.occurred_at)
        FROM (SELECT actor,kind,occurred_at,payload,owner_proof_id FROM checklist.events
          WHERE project_id=$1 AND entity_id=$2 AND kind IN (
            'task_transitioned','status_changed','status_remapped','work_claimed','work_released',
            'work_submitted','claim_revoked','work_released_native_closure','review_requested',
            'review_reject','human_approval_reject','task_completed') ORDER BY seq DESC LIMIT 1) e
        WHERE length(btrim(e.payload->>'reason'))>0
          AND (CASE WHEN e.payload ? 'to_status_id' THEN e.payload->>'to_status_id'=$3
                    WHEN e.kind='work_released' THEN $4 IN ('queued','review') ELSE true END)")
        .bind(p).bind(task).bind(value["status_id"].as_str()).bind(value["status_category"].as_str())
        .fetch_optional(db).await?)
}

pub mod mutations;
