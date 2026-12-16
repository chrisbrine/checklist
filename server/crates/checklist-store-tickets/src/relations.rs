use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::HashMap;

use super::task_ref;

#[macro_export]
macro_rules! sql_edge { () => { "r.details || jsonb_strip_nulls(jsonb_build_object(
    'id',r.id,'project_id',r.project_id,'revision',r.revision,'source_task_id',r.source_task_id,
    'target_task_id',CASE WHEN r.state <> 'unresolved' AND r.details->>'original_target_task_id' IS NULL THEN r.target_task_id END,
    'relation',r.relation,'required',r.required,'state',r.state,'created_at',r.created_at))" }; }

#[derive(sqlx::FromRow)]
struct PrerequisiteRow {
    source_task_id: String,
    edge: Value,
    target_id: Option<String>,
    key: Option<String>,
    title: Option<String>,
    revision: Option<i64>,
    category: Option<String>,
    status: Option<String>,
    purged: Option<bool>,
    archived: Option<bool>,
    trashed: Option<bool>,
    disposition: Option<String>,
}

pub async fn prerequisites(
    db: &mut PgConnection,
    p: &str,
    task: &str,
) -> Result<Vec<Value>, Error> {
    Ok(prerequisites_many(db, p, &[task])
        .await?
        .remove(task)
        .unwrap_or_default())
}

pub(crate) async fn prerequisites_many(
    db: &mut PgConnection,
    p: &str,
    tasks: &[&str],
) -> Result<HashMap<String, Vec<Value>>, Error> {
    if tasks.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<PrerequisiteRow> = sqlx::query_as(concat!(
        "SELECT source_task_id::text, edge, target_id, key, title, revision, category, status,
            purged, archived, trashed, disposition
         FROM (
            SELECT r.source_task_id, ",
        sql_edge!(),
        " AS edge, t.id::text AS target_id, t.key, t.title, t.revision::bigint AS revision,
                s.category, s.name AS status, t.purged, t.archived, t.trashed,
                t.details->>'disposition' AS disposition,
                row_number() OVER (PARTITION BY r.source_task_id ORDER BY r.created_at NULLS FIRST, r.id) AS rn
            FROM checklist.relations r
            LEFT JOIN checklist.tickets t
              ON t.project_id=r.project_id AND t.id=r.target_task_id AND r.state<>'unresolved'
            LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
            WHERE r.project_id=$1 AND r.source_task_id=ANY($2::text[])
              AND r.state<>'removed' AND r.relation='depends_on'
         ) ranked WHERE rn<=1001 ORDER BY source_task_id, rn"
    ))
    .bind(p)
    .bind(tasks)
    .fetch_all(db)
    .await?;
    let mut grouped: HashMap<String, Vec<Value>> = HashMap::new();
    for row in rows {
        let source = row.source_task_id.clone();
        let entry = grouped.entry(source).or_default();
        entry.push(format_prerequisite(row));
        if entry.len() > 1000 {
            return Err(Error::Conflict);
        }
    }
    Ok(grouped)
}

fn format_prerequisite(row: PrerequisiteRow) -> Value {
    let mut data = json!({
        "relation_id": row.edge["id"],
        "required": row.edge["required"].as_bool().unwrap_or(true),
        "state": row.edge["state"],
    });
    let Some(target) = row.target_id else {
        let reference = row.edge["target_legacy_ref"]
            .as_str()
            .or(row.edge["original_target_task_id"].as_str())
            .unwrap_or("unknown ticket");
        data["resolved"] = json!(false);
        data["satisfied"] = json!(false);
        data["legacy_reference"] = json!(reference);
        data["reason"] = json!(format!("Unresolved prerequisite: {reference}."));
        return data;
    };
    let purged = row.purged == Some(true);
    let trashed = row.trashed == Some(true);
    let category = if purged {
        "purged"
    } else {
        row.category.as_deref().unwrap_or("unknown")
    };
    let disposition = row.disposition.as_deref().unwrap_or("open");
    let key = row.key.as_deref().unwrap_or(&target);
    let satisfied = category == "done" && !trashed && disposition != "superseded";
    let status = if purged {
        "Purged ticket"
    } else {
        row.status.as_deref().unwrap_or("Unknown")
    };
    let title = row.title.as_deref().unwrap_or("");
    data["resolved"] = json!(true);
    data["satisfied"] = json!(satisfied);
    data["task_id"] = json!(target);
    data["key"] = json!(key);
    data["title"] = json!(title);
    data["task_revision"] = json!(row.revision.unwrap_or(1));
    data["status_category"] = json!(category);
    data["status_name"] = json!(status);
    data["archived"] = json!(row.archived.unwrap_or(false));
    data["trashed"] = json!(trashed);
    data["disposition"] = json!(disposition);
    if !satisfied {
        let condition = prerequisite_condition(purged, trashed, disposition, category);
        data["reason"] = json!(format!(
            "Prerequisite {key} {title:?} must be Done (currently {condition}). Canceled work does not satisfy a prerequisite."
        ));
    }
    data
}

fn prerequisite_condition<'a>(
    purged: bool,
    trashed: bool,
    disposition: &str,
    category: &'a str,
) -> &'a str {
    if purged {
        "purged"
    } else if trashed {
        "trashed"
    } else if disposition == "superseded" {
        "superseded duplicate"
    } else {
        category
    }
}

pub(crate) async fn canonical_many(
    db: &mut PgConnection,
    p: &str,
    duplicate_tasks: &[&str],
) -> Result<HashMap<String, String>, Error> {
    if duplicate_tasks.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(String, String)> = sqlx::query_as(
        "WITH RECURSIVE route(origin, id, next) AS (
            SELECT id, id, details->>'duplicate_of_task_id'
            FROM checklist.tickets WHERE project_id=$1 AND id=ANY($2::text[])
            UNION
            SELECT r.origin, t.id, t.details->>'duplicate_of_task_id'
            FROM route r JOIN checklist.tickets t ON t.project_id=$1 AND t.id=r.next
         ) SELECT origin::text, id::text FROM route WHERE next IS NULL",
    )
    .bind(p)
    .bind(duplicate_tasks)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().collect())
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
    canonical_many(db, p, &[task])
        .await?
        .remove(task)
        .ok_or(Error::Conflict)
}

async fn aliases(db: &mut PgConnection, p: &str, task: Option<&str>) -> Result<Vec<Value>, Error> {
    if let Some(task) = task {
        return Ok(sqlx::query_scalar(
            "SELECT details || jsonb_strip_nulls(jsonb_build_object('id',id,'project_id',project_id,
            'task_id',task_id,'revision',revision,'state',state,'created_at',created_at))
            FROM checklist.workflow_records WHERE project_id=$1 AND task_id=$2 AND family='task_alias'
            ORDER BY created_at NULLS FIRST,id LIMIT 1001",
        )
        .bind(p)
        .bind(task)
        .fetch_all(db)
        .await?);
    }
    Ok(sqlx::query_scalar(
        "SELECT details || jsonb_strip_nulls(jsonb_build_object('id',id,'project_id',project_id,
        'task_id',task_id,'revision',revision,'state',state,'created_at',created_at))
        FROM checklist.workflow_records WHERE project_id=$1 AND family='task_alias'
        ORDER BY created_at NULLS FIRST,id LIMIT 1001",
    )
    .bind(p)
    .fetch_all(db)
    .await?)
}

async fn relation_rows(
    db: &mut PgConnection,
    p: &str,
    id: Option<&str>,
) -> Result<Vec<Value>, Error> {
    if let Some(id) = id {
        return Ok(sqlx::query_scalar(concat!(
            "WITH matched AS (
                SELECT r.* FROM checklist.relations r
                WHERE r.project_id=$1 AND r.source_task_id=$2 AND r.state<>'removed'
                UNION ALL
                SELECT r.* FROM checklist.relations r
                WHERE r.project_id=$1 AND r.target_task_id=$2 AND r.source_task_id IS DISTINCT FROM $2
                  AND r.state<>'removed'
            )
            SELECT ",
            sql_edge!(),
            " FROM matched r ORDER BY r.created_at NULLS FIRST,r.id LIMIT 1001"
        ))
        .bind(p)
        .bind(id)
        .fetch_all(db)
        .await?);
    }
    Ok(sqlx::query_scalar(concat!(
        "SELECT ",
        sql_edge!(),
        " FROM checklist.relations r
        WHERE r.project_id=$1 AND r.state<>'removed'
        ORDER BY r.created_at NULLS FIRST,r.id LIMIT 1001"
    ))
    .bind(p)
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
    let rows = relation_rows(db, p, id).await?;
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
