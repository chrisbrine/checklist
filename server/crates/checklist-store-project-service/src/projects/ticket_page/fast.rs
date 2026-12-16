use super::{counts, keyset::*};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(super) struct FastPage {
    pub scoped: i64,
    pub matched: i64,
    pub units: Vec<KeyedUnit>,
    pub categories: Value,
}

#[derive(serde::Deserialize)]
struct WorkerRow {
    project_id: String,
    id: String,
    storage_order: i64,
}

pub(super) async fn read_worker(
    db: &mut PgConnection,
    ids: &[&str],
    archived: bool,
    cursor: Option<&TicketCursor>,
    limit: i64,
) -> Result<FastPage, Error> {
    if ids.is_empty() {
        return Ok(empty_fast_page());
    }
    let buckets = counts::buckets_for(false, "tickets", archived);
    let (total, raw): (i64, Value) = match cursor {
        None => {
            let sql = include_str!("fast_worker.sql")
                .replace("/*BOUND*/", "")
                .replace("/*DIR*/", "");
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(ids)
                .bind(archived)
                .bind(limit)
                .bind(buckets)
                .fetch_one(db)
                .await?
        }
        Some(c) => {
            let (op, dir) = if c.backward { ("<", "DESC") } else { (">", "") };
            let bound = format!(
                "AND t.storage_order {op}= $5 AND (t.storage_order,t.id COLLATE \"C\",t.project_id COLLATE \"C\") {op} ($5,$6::text COLLATE \"C\",$7::text COLLATE \"C\")"
            );
            let sql = include_str!("fast_worker.sql")
                .replace("/*BOUND*/", &bound)
                .replace("/*DIR*/", dir);
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(ids)
                .bind(archived)
                .bind(limit)
                .bind(buckets)
                .bind(c.storage_order)
                .bind(&c.id)
                .bind(&c.project_id)
                .fetch_one(db)
                .await?
        }
    };
    let rows: Vec<WorkerRow> = serde_json::from_value(raw).map_err(|_| Error::Conflict)?;
    let units = rows.into_iter().map(worker_unit).collect();
    Ok(FastPage {
        scoped: total,
        matched: total,
        units,
        categories: json!([]),
    })
}

pub(super) async fn read_board(
    db: &mut PgConnection,
    ids: &[&str],
    surface: &str,
    include_triages: bool,
    cursor: Option<&TicketCursor>,
    limit: i64,
) -> Result<FastPage, Error> {
    if ids.is_empty() {
        return Ok(empty_fast_page());
    }
    let backward = cursor.is_some_and(|c| c.backward);
    let (op, dir, nulls) = if backward {
        ("<", "DESC", "NULLS LAST")
    } else {
        (">", "ASC", "NULLS FIRST")
    };
    let sql = include_str!("fast_board.sql")
        .replace("/*OP*/", op)
        .replace("/*DIR*/", dir)
        .replace("/*NULLS*/", nulls);
    let cursor_val = cursor
        .map(serde_json::to_value)
        .transpose()
        .map_err(|_| Error::Conflict)?;
    let (total, categories, window): (i64, Value, Value) = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(ids)
        .bind(surface == "archived")
        .bind(include_triages)
        .bind(cursor_val)
        .bind(backward)
        .bind(limit)
        .fetch_one(db)
        .await?;
    let units: Vec<KeyedUnit> = serde_json::from_value(window).map_err(|_| Error::Conflict)?;
    Ok(FastPage {
        scoped: total,
        matched: total,
        units,
        categories,
    })
}

pub(super) async fn read_delta(
    db: &mut PgConnection,
    ids: &[&str],
    task_ids: &[String],
    surface: &str,
    owner_view: bool,
    archived: bool,
) -> Result<(i64, Vec<KeyedUnit>), Error> {
    let scoped = counts::scoped_count(db, ids, owner_view, surface, archived).await?;
    let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT t.project_id::text, t.id::text, CASE WHEN $4 THEN m.triage_id::text END
         FROM checklist.tickets t
         LEFT JOIN checklist.triage_memberships m
           ON m.project_id = t.project_id AND m.task_id = t.id AND m.exited_at IS NULL
         WHERE t.project_id = ANY($1::text[]) AND t.id = ANY($2::text[])
           AND NOT t.purged AND t.trashed = $3
         ORDER BY t.project_id, t.id",
    )
    .bind(ids)
    .bind(task_ids)
    .bind(surface == "trash")
    .bind(owner_view && matches!(surface, "tickets" | "archived"))
    .fetch_all(db)
    .await?;
    let units = rows
        .into_iter()
        .map(|(project_id, id, group_id)| KeyedUnit {
            cursor: TicketCursor::default(),
            project_id,
            id: Some(id),
            group_id,
            group_matched: 0,
        })
        .collect();
    Ok((scoped, units))
}

fn empty_fast_page() -> FastPage {
    FastPage {
        scoped: 0,
        matched: 0,
        units: Vec::new(),
        categories: json!([]),
    }
}

fn worker_unit(row: WorkerRow) -> KeyedUnit {
    KeyedUnit {
        cursor: TicketCursor {
            kind_rank: 1,
            row_rank: 1,
            storage_order: row.storage_order,
            id: row.id.clone(),
            project_id: row.project_id.clone(),
            ..TicketCursor::default()
        },
        project_id: row.project_id,
        id: Some(row.id),
        group_id: None,
        group_matched: 0,
    }
}
