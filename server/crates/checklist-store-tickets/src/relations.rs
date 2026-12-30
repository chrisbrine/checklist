use checklist_store_core::Error;
use checklist_store_core::ticket_batch::{PrerequisiteRow, format_prerequisite};
use serde_json::{Map, Value, json};
use sqlx::PgConnection;
use std::collections::HashMap;

use super::task_ref;

#[macro_export]
macro_rules! sql_edge { () => { "r.details || jsonb_strip_nulls(jsonb_build_object(
    'id',r.id,'project_id',r.project_id,'revision',r.revision,'source_task_id',r.source_task_id,
    'target_task_id',CASE WHEN r.state <> 'unresolved' AND r.details->>'original_target_task_id' IS NULL THEN r.target_task_id END,
    'relation',r.relation,'required',r.required,'state',r.state,'created_at',r.created_at))" }; }

macro_rules! sql_alias {
    () => {
        "SELECT details || jsonb_strip_nulls(jsonb_build_object('id',id,'project_id',project_id,
     'task_id',task_id,'revision',revision,'state',state,'created_at',created_at))
     FROM checklist.workflow_records WHERE project_id=$1 AND family='task_alias'"
    };
}

pub async fn prerequisites(
    db: &mut PgConnection,
    p: &str,
    task: &str,
) -> Result<Vec<Value>, Error> {
    Ok(Box::pin(prerequisites_many(db, p, &[task]))
        .await?
        .remove(task)
        .unwrap_or_default())
}

pub async fn prerequisites_many(
    db: &mut PgConnection,
    p: &str,
    tasks: &[&str],
) -> Result<HashMap<String, Vec<Value>>, Error> {
    if tasks.is_empty() {
        return Ok(HashMap::new());
    }
    let q = sqlx::query_as::<_, PrerequisiteRow>(concat!(
        "SELECT source_task_id::text, edge, target_id, key, title, revision, category, status, purged, archived, trashed, disposition
         FROM (SELECT r.source_task_id, ",
        sql_edge!(),
        " AS edge, t.id::text AS target_id, t.key, t.title, t.revision::bigint AS revision,
                s.category, s.name AS status, t.purged, t.archived, t.trashed, t.details->>'disposition' AS disposition,
                row_number() OVER (PARTITION BY r.source_task_id ORDER BY r.created_at NULLS FIRST, r.id) AS rn
            FROM checklist.relations r
            LEFT JOIN checklist.tickets t ON t.project_id=r.project_id AND t.id=r.target_task_id AND r.state<>'unresolved'
            LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
            WHERE r.project_id=$1 AND r.source_task_id=ANY($2::text[]) AND r.state<>'removed' AND r.relation='depends_on'
         ) ranked WHERE rn<=1001 ORDER BY source_task_id, rn"
    ));
    let mut grouped: HashMap<String, Vec<Value>> = HashMap::new();
    for row in q.bind(p).bind(tasks).fetch_all(db).await? {
        let e = grouped.entry(row.source_task_id.clone()).or_default();
        e.push(format_prerequisite(row));
        if e.len() > 1000 {
            return Err(Error::Conflict);
        }
    }
    Ok(grouped)
}

pub(crate) async fn canonical_many(
    db: &mut PgConnection,
    p: &str,
    dups: &[&str],
) -> Result<HashMap<String, String>, Error> {
    if dups.is_empty() {
        return Ok(HashMap::new());
    }
    let q = sqlx::query_as::<_, (String, String)>(
        "WITH RECURSIVE route(origin, id, next) AS (
            SELECT id, id, details->>'duplicate_of_task_id' FROM checklist.tickets WHERE project_id=$1 AND id=ANY($2::text[])
            UNION
            SELECT r.origin, t.id, t.details->>'duplicate_of_task_id' FROM route r JOIN checklist.tickets t ON t.project_id=$1 AND t.id=r.next
         ) SELECT origin::text, id::text FROM route WHERE next IS NULL",
    );
    Ok(q.bind(p)
        .bind(dups)
        .fetch_all(db)
        .await?
        .into_iter()
        .collect())
}

async fn aliases(db: &mut PgConnection, p: &str, task: Option<&str>) -> Result<Vec<Value>, Error> {
    let rows = if let Some(t) = task {
        sqlx::query_scalar(concat!(
            sql_alias!(),
            " AND task_id=$2 ORDER BY created_at NULLS FIRST,id LIMIT 1001"
        ))
        .bind(p)
        .bind(t)
        .fetch_all(db)
        .await?
    } else {
        sqlx::query_scalar(concat!(
            sql_alias!(),
            " ORDER BY created_at NULLS FIRST,id LIMIT 1001"
        ))
        .bind(p)
        .fetch_all(db)
        .await?
    };
    Ok(rows)
}

async fn relation_rows(
    db: &mut PgConnection,
    p: &str,
    id: Option<&str>,
) -> Result<Vec<Value>, Error> {
    let rows = if let Some(id) = id {
        sqlx::query_scalar(concat!(
            "WITH matched AS (
                SELECT r.* FROM checklist.relations r WHERE r.project_id=$1 AND r.source_task_id=$2 AND r.state<>'removed'
                UNION ALL
                SELECT r.* FROM checklist.relations r WHERE r.project_id=$1 AND r.target_task_id=$2
                  AND r.source_task_id IS DISTINCT FROM $2 AND r.state<>'removed'
            ) SELECT ", sql_edge!(), " FROM matched r ORDER BY r.created_at NULLS FIRST,r.id LIMIT 1001"
        ))
        .bind(p).bind(id).fetch_all(db).await?
    } else {
        sqlx::query_scalar(concat!(
            "SELECT ", sql_edge!(),
            " FROM checklist.relations r WHERE r.project_id=$1 AND r.state<>'removed' ORDER BY r.created_at NULLS FIRST,r.id LIMIT 1001"
        ))
        .bind(p).fetch_all(db).await?
    };
    Ok(rows)
}

const ELIGIBILITY_KEYS: &[&str] = &[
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

pub async fn relation_list(
    db: &mut PgConnection,
    p: &str,
    reference: Option<&str>,
) -> Result<Value, Error> {
    let task = match reference {
        Some(r) => Some(task_ref(db, p, r).await?),
        None => None,
    };
    let tid = task.as_ref().and_then(|t| t["id"].as_str());
    let (rows, aliases) = (relation_rows(db, p, tid).await?, aliases(db, p, tid).await?);
    if rows.len() > 1000 || aliases.len() > 1000 {
        return Err(Error::Conflict);
    }
    let Some(task) = task.filter(|t| t["id"].is_string()) else {
        return Ok(json!({"relations":rows,"aliases":aliases}));
    };
    let needed = super::ProjectionFields {
        tags: false,
        source: false,
        prerequisites: true,
        active_attention: false,
        canonical_task_id: true,
        status_reason: false,
    };
    let proj = Box::pin(super::project_many(db, p, vec![task], needed))
        .await?
        .into_iter()
        .next()
        .ok_or(Error::Conflict)?;
    let elig: Map<String, Value> = ELIGIBILITY_KEYS
        .iter()
        .filter_map(|&k| proj.get(k).map(|v| (k.to_owned(), v.clone())))
        .collect();
    Ok(json!({"relations":rows,"aliases":aliases,"eligibility":Value::Object(elig)}))
}
