use crate::{PageWindow, facets::typed_row};
use checklist_domain::protocol::{ReadQuery, dto::History};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;

const TICKET_HISTORY_SQL: &str = concat!(
    include_str!("history/ticket_history_head.sql"),
    include_str!("../../checklist-store-core/src/visible_note.sql"),
    include_str!("history/ticket_history_tail.sql"),
);

const TRIAGE_HISTORY_SQL: &str = concat!(
    include_str!("history/triage_history_head.sql"),
    include_str!("../../checklist-store-core/src/visible_note.sql"),
    include_str!("history/triage_history_tail.sql"),
);

const TICKET_META_SQL: &str = concat!(
    include_str!("history/message_meta_head.sql"),
    " AND m.task_id = $3 AND (",
    include_str!("../../checklist-store-core/src/visible_note.sql"),
    ")",
    include_str!("history/message_meta_tail.sql"),
);

const TRIAGE_META_SQL: &str = concat!(
    include_str!("history/message_meta_head.sql"),
    " AND m.triage_id = $3 AND (",
    include_str!("../../checklist-store-core/src/visible_note.sql"),
    ")",
    include_str!("history/message_meta_tail.sql"),
);

pub async fn ticket_history(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    query: &ReadQuery,
    window: &PageWindow,
) -> Result<Vec<Value>, Error> {
    read_history(db, (project, task), query.get("kind"), window, false).await
}

pub async fn triage_history(
    db: &mut PgConnection,
    project: &str,
    triage: &str,
    query: &ReadQuery,
    window: &PageWindow,
) -> Result<Vec<Value>, Error> {
    read_history(db, (project, triage), query.get("kind"), window, true).await
}

async fn read_history(
    db: &mut PgConnection,
    (project, parent): (&str, &str),
    kind: Option<&str>,
    window: &PageWindow,
    is_triage: bool,
) -> Result<Vec<Value>, Error> {
    let sql = if is_triage {
        TRIAGE_HISTORY_SQL
    } else {
        TICKET_HISTORY_SQL
    };
    let mut rows: Vec<Value> = sqlx::query_scalar(sql)
        .bind(project)
        .bind(parent)
        .bind(kind)
        .bind(window.fetch())
        .bind(window.offset)
        .fetch_all(&mut *db)
        .await?;
    hydrate_message_semantics(db, (project, parent), is_triage, &mut rows).await?;
    rows.into_iter().map(typed_row::<History>).collect()
}

async fn hydrate_message_semantics(
    db: &mut PgConnection,
    (project, parent): (&str, &str),
    is_triage: bool,
    rows: &mut [Value],
) -> Result<(), Error> {
    let ids: Vec<String> = rows
        .iter()
        .filter(|row| row["kind"] == "message")
        .filter_map(|row| row["id"].as_str().map(str::to_owned))
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let sql = if is_triage {
        TRIAGE_META_SQL
    } else {
        TICKET_META_SQL
    };
    let meta: Vec<(String, Value)> = sqlx::query_as(sql)
        .bind(project)
        .bind(&ids)
        .bind(parent)
        .fetch_all(db)
        .await?;
    let by_id: BTreeMap<String, Value> = meta.into_iter().collect();
    for row in rows.iter_mut() {
        if row["kind"] != "message" {
            continue;
        }
        let Some(id) = row["id"].as_str() else {
            continue;
        };
        if let Some(extra) = by_id.get(id) {
            apply_message_meta(row, extra);
        }
    }
    Ok(())
}

fn apply_message_meta(row: &mut Value, extra: &Value) {
    for key in [
        "purpose",
        "action_requested",
        "expected_response_state",
        "revision_state",
    ] {
        if let Some(val) = extra.get(key).filter(|v| !v.is_null()) {
            row[key] = val.clone();
        }
    }
    if let Some(rich) = extra.get("rich").and_then(Value::as_bool) {
        row["rich"] = json!(rich);
    }
    if let Some(own) = extra.get("is_own").and_then(Value::as_bool) {
        row["is_own"] = json!(own);
    }
    if let Some(rel) = extra.get("related").and_then(Value::as_array)
        && !rel.is_empty()
    {
        row["related"] = json!(rel);
    }
}
