use super::super::raw;
use crate::sql_edge;
use checklist_store_core::Error;
use checklist_store_projects::{CommandResult, Fault, id};
use serde_json::{Value, json};
use sqlx::PgConnection;

const REMOVE_BY_ID: &str = concat!(
    "UPDATE checklist.relations r SET state='removed',
    revision=revision+1,details=details || jsonb_build_object('removed_at',statement_timestamp())
    WHERE project_id=$1 AND id=$5 AND source_task_id=$2 AND state<>'removed'
      AND ($3::text IS NULL OR target_task_id=$3) AND ($4::text IS NULL OR relation=$4)
    RETURNING ",
    sql_edge!()
);

const REMOVE_RELATED_TO: &str = concat!(
    "WITH matched AS (
        SELECT id FROM checklist.relations
        WHERE project_id=$1 AND source_task_id=$2 AND target_task_id=$3
          AND relation='related_to' AND state<>'removed'
        UNION ALL
        SELECT id FROM checklist.relations
        WHERE project_id=$1 AND source_task_id=$3 AND target_task_id=$2
          AND relation='related_to' AND state<>'removed'
    )
    UPDATE checklist.relations r SET state='removed',
    revision=revision+1,details=details || jsonb_build_object('removed_at',statement_timestamp())
    FROM matched WHERE r.project_id=$1 AND r.id=matched.id AND r.state<>'removed'
    RETURNING ",
    sql_edge!()
);

const REMOVE_DIRECTED: &str = concat!(
    "UPDATE checklist.relations r SET state='removed',
    revision=revision+1,details=details || jsonb_build_object('removed_at',statement_timestamp())
    WHERE project_id=$1 AND source_task_id=$2 AND target_task_id=$3
      AND relation=$4 AND state<>'removed'
    RETURNING ",
    sql_edge!()
);

async fn remove_edge_row(
    db: &mut PgConnection,
    p: &str,
    source: &str,
    target: Option<&str>,
    kind: Option<&str>,
    relation: Option<&str>,
) -> Result<Option<Value>, Error> {
    if let Some(relation) = relation {
        return Ok(sqlx::query_scalar(REMOVE_BY_ID)
            .bind(p)
            .bind(source)
            .bind(target)
            .bind(kind)
            .bind(relation)
            .fetch_optional(db)
            .await?);
    }
    if kind == Some("related_to") {
        return Ok(sqlx::query_scalar(REMOVE_RELATED_TO)
            .bind(p)
            .bind(source)
            .bind(target)
            .fetch_optional(db)
            .await?);
    }
    Ok(sqlx::query_scalar(REMOVE_DIRECTED)
        .bind(p)
        .bind(source)
        .bind(target)
        .bind(kind)
        .fetch_optional(db)
        .await?)
}

pub(super) async fn remove_link(
    db: &mut PgConnection,
    p: &str,
    source: &str,
    args: &Value,
) -> CommandResult {
    let target = args.get("target_task_id").map(id).transpose()?;
    if let Some(target) = target {
        raw(db, p, target).await?;
    }
    let kind = args["relation"].as_str();
    let relation = args.get("relation_id").map(id).transpose()?;
    if relation.is_none() && (target.is_none() || kind.is_none()) {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let mut edge = remove_edge_row(db, p, source, target, kind, relation)
        .await?
        .ok_or(Error::NotFound)?;
    edge["revision"] = json!(edge["revision"].as_i64().ok_or(Error::Conflict)? - 1);
    Ok(edge)
}
