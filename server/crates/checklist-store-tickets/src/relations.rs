use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;

use super::task_ref;

#[macro_export]
macro_rules! sql_edge { () => { "r.details || jsonb_strip_nulls(jsonb_build_object(
    'id',r.id,'project_id',r.project_id,'revision',r.revision,'source_task_id',r.source_task_id,
    'target_task_id',CASE WHEN r.state <> 'unresolved' AND r.details->>'original_target_task_id' IS NULL THEN r.target_task_id END,
    'relation',r.relation,'required',r.required,'state',r.state,'created_at',r.created_at))" }; }

type PrerequisiteRow = (
    Value,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<bool>,
    Option<bool>,
    Option<bool>,
    Option<String>,
);

pub async fn prerequisites(
    db: &mut PgConnection,
    p: &str,
    task: &str,
) -> Result<Vec<Value>, Error> {
    let rows: Vec<PrerequisiteRow> =
        sqlx::query_as(concat!("SELECT ",sql_edge!(),", t.id::text,t.key,t.title,t.revision::bigint,s.category,s.name,t.purged,
            t.archived,t.trashed,t.details->>'disposition' FROM checklist.relations r LEFT JOIN checklist.tickets t
            ON t.project_id=r.project_id AND t.id=r.target_task_id AND r.state<>'unresolved'
            LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
            WHERE r.project_id=$1 AND r.source_task_id=$2 AND r.state<>'removed' AND r.relation='depends_on'
            ORDER BY r.created_at NULLS FIRST,r.id LIMIT 1001"))
        .bind(p).bind(task).fetch_all(db).await?;
    if rows.len() > 1000 {
        return Err(Error::Conflict);
    }
    Ok(rows.into_iter().map(|(edge,id,key,title,revision,category,status,purged,archived,trashed,disposition)| {
        let mut data = json!({"relation_id":edge["id"],"required":edge["required"].as_bool().unwrap_or(true),"state":edge["state"]});
        if let Some(target)=id {
            let category = if purged==Some(true) { "purged" } else { category.as_deref().unwrap_or("unknown") };
            let disposition = disposition.as_deref().unwrap_or("open");
            let key = key.as_deref().unwrap_or(&target);
            let satisfied = category=="done" && trashed!=Some(true) && disposition!="superseded";
            let status = if purged==Some(true) {"Purged ticket"} else {status.as_deref().unwrap_or("Unknown")};
            let title = title.as_deref().unwrap_or("");
            data["resolved"]=json!(true);
            data["satisfied"]=json!(satisfied);
            data["task_id"]=json!(target);
            data["key"]=json!(key);
            data["title"]=json!(title);
            data["task_revision"]=json!(revision.unwrap_or(1));
            data["status_category"]=json!(category);
            data["status_name"]=json!(status);
            data["archived"]=json!(archived.unwrap_or(false));
            data["trashed"]=json!(trashed.unwrap_or(false));
            data["disposition"]=json!(disposition);
            let condition = if purged==Some(true) {"purged"} else if trashed==Some(true) {"trashed"} else if disposition=="superseded" {"superseded duplicate"} else {category};
            if !satisfied {
                data["reason"]=json!(format!("Prerequisite {key} {title:?} must be Done (currently {condition}). Canceled work does not satisfy a prerequisite."));
            }
        } else {
            let reference=edge["target_legacy_ref"].as_str().or(edge["original_target_task_id"].as_str()).unwrap_or("unknown ticket");
            data["resolved"]=json!(false);
            data["satisfied"]=json!(false);
            data["legacy_reference"]=json!(reference);
            data["reason"]=json!(format!("Unresolved prerequisite: {reference}."));
        }
        data
    }).collect())
}

pub(super) async fn canonical(
    db: &mut PgConnection,
    p: &str,
    task: &str,
    initial: &Value,
) -> Result<String, Error> {
    if initial["duplicate_of_task_id"].is_null() {
        return Ok(task.to_owned());
    }
    let terminal: Option<String> = sqlx::query_scalar("WITH RECURSIVE route(id,next) AS (
        SELECT id,details->>'duplicate_of_task_id' FROM checklist.tickets WHERE project_id=$1 AND id=$2
        UNION SELECT t.id,t.details->>'duplicate_of_task_id' FROM route r JOIN checklist.tickets t
        ON t.project_id=$1 AND t.id=r.next
    ) SELECT id::text FROM route WHERE next IS NULL")
        .bind(p).bind(task).fetch_optional(db).await?;
    terminal.ok_or(Error::Conflict)
}

async fn aliases(db: &mut PgConnection, p: &str, task: Option<&str>) -> Result<Vec<Value>, Error> {
    Ok(sqlx::query_scalar(
        "SELECT details || jsonb_strip_nulls(jsonb_build_object('id',id,'project_id',project_id,
        'task_id',task_id,'revision',revision,'state',state,'created_at',created_at))
        FROM checklist.workflow_records WHERE project_id=$1 AND ($2::text IS NULL OR task_id=$2) AND family='task_alias'
        ORDER BY created_at NULLS FIRST,id LIMIT 1001",
    )
    .bind(p)
    .bind(task)
    .fetch_all(db)
    .await?)
}

pub async fn relation_list(
    db: &mut PgConnection,
    p: &str,
    reference: Option<&str>,
) -> Result<Value, Error> {
    let task = match reference {
        Some(reference) => Some(task_ref(db, p, reference).await?),
        None => None,
    };
    let id = task.as_ref().and_then(|task| task["id"].as_str());
    let rows: Vec<Value> = sqlx::query_scalar(concat!(
        "SELECT ",
        sql_edge!(),
        " FROM checklist.relations r
        WHERE r.project_id=$1 AND ($2::text IS NULL OR r.source_task_id=$2 OR r.target_task_id=$2)
        AND r.state<>'removed' ORDER BY r.created_at NULLS FIRST,r.id LIMIT 1001"
    ))
    .bind(p)
    .bind(id)
    .fetch_all(&mut *db)
    .await?;
    let aliases = aliases(db, p, id).await?;
    if rows.len() > 1000 || aliases.len() > 1000 {
        return Err(Error::Conflict);
    }
    let (Some(task), Some(id)) = (task.as_ref(), id) else {
        return Ok(json!({"relations":rows,"aliases":aliases}));
    };
    let canonical = canonical(db, p, id, task).await?;
    let projected = super::projection(db, p, task.clone()).await?;
    let fields = [
        "prerequisites",
        "prerequisite_ids",
        "required_prerequisite_ids",
        "prerequisite_blockers",
        "prerequisites_satisfied",
        "queue_eligible",
        "pickup_eligible",
        "canonical_task_id",
        "blocked_reason",
        "effective_readiness",
    ];
    let mut eligibility = json!({"canonical_task_id":canonical});
    for field in fields {
        if let Some(value) = projected.get(field) {
            eligibility[field] = value.clone();
        }
    }
    Ok(json!({"relations":rows,"aliases":aliases,"eligibility":eligibility}))
}
