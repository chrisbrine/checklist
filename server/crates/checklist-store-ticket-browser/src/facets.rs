use crate::PageWindow;
use checklist_domain::protocol::dto::Taxon;
use checklist_store_core::Error;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::HashMap;

const STATUSES_SQL: &str = "SELECT jsonb_build_object('id',id,'project_id',project_id,'name',name,
  'revision',revision::text,'category',category,'color',color,'sort_order',sort_order::text,'retired',retired)
  FROM checklist.statuses WHERE project_id=ANY($1::text[]) ORDER BY sort_order,project_id,id LIMIT $2";

const TAGS_SQL: &str = "SELECT jsonb_build_object('id',id,'project_id',project_id,'name',name,
  'revision',revision::text,'category',NULL::text,'color',color,'sort_order',sort_order::text,'retired',retired)
  FROM checklist.tags WHERE project_id=ANY($1::text[]) ORDER BY sort_order,project_id,id LIMIT $2";

pub(crate) fn typed_row<T: DeserializeOwned + Serialize>(value: Value) -> Result<Value, Error> {
    let value: T = serde_json::from_value(value).map_err(|_| Error::Conflict)?;
    serde_json::to_value(value).map_err(|_| Error::Conflict)
}

pub(crate) fn detail_envelope<T: DeserializeOwned + Serialize>(
    value: Value,
) -> Result<Value, Error> {
    let item = typed_row::<T>(value)?;
    Ok(json!({"schema_version": 1, "item": item}))
}

pub async fn taxonomy(
    db: &mut PgConnection,
    ids: &[&str],
) -> Result<(Vec<Value>, Vec<Value>), Error> {
    Ok((
        taxa(db, ids, STATUSES_SQL, 10_000).await?,
        taxa(db, ids, TAGS_SQL, 10_000).await?,
    ))
}

pub async fn inline_taxonomy(
    db: &mut PgConnection,
    ids: &[&str],
    limit: usize,
) -> Result<(Vec<Value>, Vec<Value>), Error> {
    Ok((
        taxa_bounded(db, ids, STATUSES_SQL, limit).await?,
        taxa_bounded(db, ids, TAGS_SQL, limit).await?,
    ))
}

async fn facet_rows(
    db: &mut PgConnection,
    ids: &[&str],
    query: &'static str,
    max_rows: usize,
) -> Result<Vec<Value>, Error> {
    let rows: Vec<Value> = sqlx::query_scalar(query)
        .bind(ids)
        .bind((max_rows + 1) as i64)
        .fetch_all(db)
        .await?;
    if rows.len() > max_rows {
        return Err(Error::ResultTooLarge);
    }
    Ok(rows)
}

async fn taxa(
    db: &mut PgConnection,
    ids: &[&str],
    query: &'static str,
    max_rows: usize,
) -> Result<Vec<Value>, Error> {
    facet_rows(db, ids, query, max_rows)
        .await?
        .into_iter()
        .map(typed_row::<Taxon>)
        .collect()
}

async fn taxa_bounded(
    db: &mut PgConnection,
    ids: &[&str],
    query: &'static str,
    limit: usize,
) -> Result<Vec<Value>, Error> {
    let rows: Vec<Value> = sqlx::query_scalar(query)
        .bind(ids)
        .bind(limit as i64)
        .fetch_all(db)
        .await?;
    rows.into_iter().map(typed_row::<Taxon>).collect()
}

pub(crate) async fn ticket_rows(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    window: &PageWindow,
    sql: impl sqlx::SqlSafeStr,
) -> Result<Vec<Value>, Error> {
    Ok(sqlx::query_scalar(sql)
        .bind(project)
        .bind(task)
        .bind(window.fetch())
        .bind(window.offset)
        .fetch_all(db)
        .await?)
}

pub(crate) fn split_keys<'a>(keys: &[(&'a str, &'a str)]) -> (Vec<&'a str>, Vec<&'a str>) {
    keys.iter().copied().unzip()
}

pub(crate) async fn keyed_batch(
    db: &mut PgConnection,
    keys: &[(&str, &str)],
    sql: String,
    project: impl Fn(Value) -> Result<Value, Error>,
) -> Result<HashMap<(String, String), Value>, Error> {
    if keys.is_empty() {
        return Ok(HashMap::new());
    }
    let (projects, ids) = split_keys(keys);
    let rows: Vec<(String, String, Value)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(&projects)
        .bind(&ids)
        .fetch_all(db)
        .await?;
    rows.into_iter()
        .map(|(project_id, id, row)| Ok(((project_id, id), project(row)?)))
        .collect()
}
