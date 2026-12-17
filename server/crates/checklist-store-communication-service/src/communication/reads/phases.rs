use super::*;
use checklist_domain::communication::delivery_timeline::{build_timeline, sanitize_route_receipt};
use std::sync::OnceLock;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

static DELIVERIES_SQL: OnceLock<String> = OnceLock::new();

/// The delivery query with `DELIVERY_FIELDS` expanded once.
fn deliveries_sql() -> &'static str {
    DELIVERIES_SQL.get_or_init(|| {
        format!(
            "SELECT {DELIVERY_FIELDS},d.details->'transport_receipt',d.details->'route_receipts',
                d.details->>'reaction',d.details->>'disposition_id'
             FROM checklist.deliveries d
             WHERE d.project_id=$1 AND d.message_id=$2 ORDER BY d.storage_order"
        )
    })
}

type DeliveryRow = (
    Value,
    Option<Value>,
    Option<Value>,
    Option<String>,
    Option<String>,
);

pub(super) async fn deliveries(
    db: &mut PgConnection,
    project: &str,
    id: &str,
) -> Result<Vec<Value>, ReadError> {
    let rows: Vec<DeliveryRow> = sqlx::query_as(deliveries_sql())
        .bind(project)
        .bind(id)
        .fetch_all(db)
        .await?;
    let mut deliveries = Vec::with_capacity(rows.len());
    for (mut row, transport, history, reaction, disposition) in rows {
        if let Some(public) = transport.as_ref().and_then(route_receipt) {
            row["route_receipt"] = public;
        }
        let receipts = sanitize_history(history.as_ref(), transport.as_ref());
        let raw_state = row["state"].as_str().unwrap_or("queued").to_owned();
        normalize_unix_timestamp(&mut row, "addressed_at");
        normalize_unix_timestamp(&mut row, "fenced_at");
        let received = explicitly_received(&raw_state, row["acknowledged_at"].is_string());
        let addressed = raw_state == "addressed" || !row["addressed_at"].is_null();
        if let Some(ref reaction) = reaction {
            row["reaction"] = json!(reaction);
        }
        if let Some(ref disposition) = disposition {
            row["disposition_id"] = json!(disposition);
        }
        let timeline = build_timeline(&row, &receipts);
        let state = match raw_state.as_str() {
            "addressed" | "acknowledged" => "acknowledged",
            "fenced" => "fenced",
            "quarantined" => "quarantined",
            "delivered" => "delivered",
            _ => "queued",
        };
        row["state"] = json!(state);
        row["explicitly_received"] = json!(received);
        row["addressed"] = json!(addressed);
        row["route_receipts"] = json!(receipts);
        row["timeline"] = json!(timeline);
        deliveries.push(row);
    }
    Ok(deliveries)
}

fn normalize_unix_timestamp(row: &mut Value, field: &str) {
    if let Some(secs) = row.get(field).and_then(Value::as_i64)
        && let Ok(dt) = OffsetDateTime::from_unix_timestamp(secs)
        && let Ok(text) = dt.format(&Rfc3339)
    {
        row[field] = json!(text);
    }
}

fn sanitize_history(history: Option<&Value>, latest: Option<&Value>) -> Vec<Value> {
    if let Some(entries) = history.and_then(Value::as_array) {
        return entries.iter().filter_map(sanitize_route_receipt).collect();
    }
    latest.and_then(sanitize_route_receipt).into_iter().collect()
}

#[cfg(test)]
#[test]
fn deliveries_sql_is_built_once_with_the_fields_expanded() {
    let sql = deliveries_sql();
    assert!(std::ptr::eq(sql, deliveries_sql()));
    assert!(
        sql.starts_with(&format!("SELECT {DELIVERY_FIELDS},"))
            && !sql.contains("{DELIVERY_FIELDS}")
    );
}
