use super::*;
use std::sync::OnceLock;

static LOAD_SQL: OnceLock<String> = OnceLock::new();

/// The received page query with `RECEIVED_JOIN` expanded once.
fn load_sql() -> &'static str {
    LOAD_SQL.get_or_init(|| {
        format!("WITH boundary AS (
            SELECT d.project_id,m.task_id,m.created_at,d.id
            FROM checklist.deliveries d JOIN checklist.messages m
              ON m.project_id=d.project_id AND m.id=d.message_id
            WHERE d.recipient_session_id=$1 AND d.project_id=ANY($2::text[]) AND d.storage_order=$4
         ) SELECT d.storage_order,jsonb_build_object(
         'project_id',m.project_id,'task_id',m.task_id,'task_key',t.key,'status_category',st.category,
         'message_id',m.id,'sender',jsonb_build_object('id',m.author,'session_id',m.author_session_id,
          'display_name',CASE WHEN m.author_kind='owner' THEN 'You' ELSE COALESCE(sender.details->>'label',m.author) END),
         'origin',m.origin,'kind',m.kind,'created_at',m.created_at,'delivery_id',d.id,
         'purpose',m.details->'purpose','action_requested',m.details->'action_requested',
         'expected_response',m.details->'expected_response',
         'recipient_generation',d.recipient_generation::text,'state',d.state,'external_outcome',d.external_outcome,
         'delivery_created_at',d.created_at,'delivery_updated_at',d.updated_at,'acknowledged_at',d.acknowledged_at),
         left(m.body,8193), octet_length(m.body)
         {RECEIVED_JOIN} AND ($4=0 OR EXISTS (
            SELECT 1 FROM boundary b WHERE d.project_id COLLATE \"C\">b.project_id COLLATE \"C\"
              OR d.project_id=b.project_id AND
                ((b.task_id IS NULL AND m.task_id IS NOT NULL) OR m.task_id COLLATE \"C\">b.task_id COLLATE \"C\"
                 OR m.task_id IS NOT DISTINCT FROM b.task_id
                    AND (m.created_at<b.created_at OR (m.created_at=b.created_at AND d.id COLLATE \"C\">b.id COLLATE \"C\")))))
         ORDER BY d.project_id COLLATE \"C\",m.task_id COLLATE \"C\" NULLS FIRST,
             m.created_at DESC,d.id COLLATE \"C\" LIMIT $3")
    })
}

pub(super) async fn load(
    db: &mut PgConnection,
    query: &ReceivedQuery<'_>,
    projects: &[&str],
    limit: i64,
    after: i64,
) -> Result<Vec<(i64, Value, String, i32)>, ReadError> {
    let rows = sqlx::query_as::<_, (i64, Value, String, i32)>(load_sql())
        .bind(query.session)
        .bind(projects)
        .bind(limit + 1)
        .bind(after)
        .fetch_all(db)
        .await?;
    Ok(rows)
}
pub(super) fn record((_, mut row, body, len): (i64, Value, String, i32)) -> Value {
    let (body, cut) = preview(&body, 8192);
    row["body_preview"] = json!(body);
    row["body_truncated"] = json!(cut || len as usize > body.len());
    row["thread_closed"] = json!(row["status_category"].as_str().is_some_and(closed_status));
    row["received"] = json!(explicitly_received(
        row["state"].as_str().unwrap_or_default(),
        row["acknowledged_at"].is_string()
    ));
    row
}

#[cfg(test)]
#[test]
fn load_sql_is_built_once_with_the_join_expanded() {
    let sql = load_sql();
    assert!(std::ptr::eq(sql, load_sql()));
    // The expanded join selects the sender and keeps the recipient filter.
    assert!(
        sql.contains("JOIN checklist.sessions sender") && sql.contains("d.recipient_session_id=$1")
    );
    assert!(!sql.contains("{RECEIVED_JOIN}"));
}
