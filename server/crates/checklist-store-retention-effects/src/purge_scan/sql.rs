use checklist_store_core::Error;
use sqlx::PgConnection;
use std::collections::{HashMap, VecDeque};
use uuid::Uuid;

pub(super) type ReceiptKey = (String, String);

const PAGE_SQL: &str = concat!(
    include_str!("page_head.sql"),
    include_str!("check_terminal.sql"),
    include_str!("page_tail.sql"),
);

const CHANGED_SQL: &str = concat!(
    include_str!("changed_head.sql"),
    include_str!("check_terminal.sql"),
    include_str!("changed_tail.sql"),
);

const BODIES_SQL: &str = include_str!("bodies.sql");

#[derive(Clone, Debug)]
pub(super) struct Body {
    pub(super) principal: String,
    pub(super) command: String,
    pub(super) payload: Uuid,
    pub(super) bytes: i64,
    pub(super) protected: bool,
}

#[derive(sqlx::FromRow)]
pub(super) struct PageRow {
    pub(super) principal: String,
    pub(super) command_id: String,
    pub(super) protected: bool,
    pub(super) scope_match: bool,
    pub(super) matched_keys: Vec<String>,
    pub(super) payload_id: Option<Uuid>,
    pub(super) bytes: Option<i64>,
    pub(super) more: bool,
}

#[derive(sqlx::FromRow)]
pub(super) struct ChangedRow {
    pub(super) principal: String,
    pub(super) command_id: String,
    pub(super) terminal: bool,
    pub(super) protected: bool,
    pub(super) scope_match: bool,
    pub(super) matched_keys: Vec<String>,
    pub(super) payload_id: Option<Uuid>,
    pub(super) bytes: Option<i64>,
}

#[derive(sqlx::FromRow)]
pub(super) struct BodyRow {
    pub(super) principal: String,
    pub(super) command_id: String,
    pub(super) corrupt: bool,
    pub(super) matched_keys: Vec<String>,
}

pub(super) async fn query_page(
    db: &mut PgConnection,
    project: &str,
    all_keys: &[String],
    after: &ReceiptKey,
    limit: i64,
) -> Result<Vec<PageRow>, Error> {
    Ok(sqlx::query_as::<_, PageRow>(PAGE_SQL)
        .bind(project)
        .bind(all_keys)
        .bind(&after.0)
        .bind(&after.1)
        .bind(limit)
        .fetch_all(db)
        .await?)
}

pub(super) async fn query_changed(
    db: &mut PgConnection,
    project: &str,
    all_keys: &[String],
    horizon: &str,
) -> Result<Vec<ChangedRow>, Error> {
    Ok(sqlx::query_as::<_, ChangedRow>(CHANGED_SQL)
        .bind(project)
        .bind(all_keys)
        .bind(horizon)
        .fetch_all(db)
        .await?)
}

pub(super) fn batch_count(bodies: &VecDeque<Body>, max_bytes: i64) -> usize {
    let mut bytes = 0_i64;
    bodies
        .iter()
        .take_while(|body| {
            bytes = bytes.saturating_add(body.bytes);
            bytes <= max_bytes
        })
        .count()
        .max(1)
}

pub(super) async fn query_body_batch(
    db: &mut PgConnection,
    bodies: &VecDeque<Body>,
    count: usize,
    all_keys: &[String],
) -> Result<Vec<BodyRow>, Error> {
    let principals: Vec<&str> = bodies
        .iter()
        .take(count)
        .map(|b| b.principal.as_str())
        .collect();
    let commands: Vec<&str> = bodies
        .iter()
        .take(count)
        .map(|b| b.command.as_str())
        .collect();
    let payloads: Vec<Uuid> = bodies.iter().take(count).map(|b| b.payload).collect();
    Ok(sqlx::query_as::<_, BodyRow>(BODIES_SQL)
        .bind(&principals)
        .bind(&commands)
        .bind(&payloads)
        .bind(all_keys)
        .fetch_all(db)
        .await?)
}

pub(super) async fn drain_body_batches(
    db: &mut PgConnection,
    pending: &mut VecDeque<Body>,
    all_keys: &[String],
    max_bytes: i64,
) -> Result<HashMap<ReceiptKey, BodyRow>, Error> {
    let mut out = HashMap::new();
    while !pending.is_empty() {
        let count = batch_count(pending, max_bytes);
        let hits = query_body_batch(db, pending, count, all_keys).await?;
        pending.drain(..count);
        for hit in hits {
            out.insert((hit.principal.clone(), hit.command_id.clone()), hit);
        }
    }
    Ok(out)
}

pub(super) async fn snapshot_state(db: &mut PgConnection) -> Result<(String, String), Error> {
    Ok(sqlx::query_as(
        "SELECT pg_snapshot_xmin(s)::text,s::text FROM (SELECT pg_current_snapshot() AS s) cur",
    )
    .fetch_one(db)
    .await?)
}
