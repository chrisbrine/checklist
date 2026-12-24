use super::*;
use checklist_domain::communication::delivery_timeline::{build_timeline, sanitize_route_receipt};
use std::sync::OnceLock;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

static DELIVERIES_SQL: OnceLock<String> = OnceLock::new();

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

type Row = (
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
    let q = sqlx::query_as::<_, Row>(deliveries_sql()).bind(project);
    Ok(q.bind(id)
        .fetch_all(db)
        .await?
        .into_iter()
        .map(fmt)
        .collect())
}

fn fmt((mut row, transport, history, reaction, disposition): Row) -> Value {
    if let Some(p) = transport.as_ref().and_then(route_receipt) {
        row["route_receipt"] = p;
    }
    let arr = history.as_ref().and_then(Value::as_array);
    let receipts: Vec<Value> = match arr {
        Some(es) => es.iter().filter_map(sanitize_route_receipt).collect(),
        None => transport
            .as_ref()
            .and_then(sanitize_route_receipt)
            .into_iter()
            .collect(),
    };
    let raw = row["state"].as_str().unwrap_or("queued").to_owned();
    for f in ["addressed_at", "fenced_at"] {
        let dt = row
            .get(f)
            .and_then(Value::as_i64)
            .and_then(|s| OffsetDateTime::from_unix_timestamp(s).ok());
        if let Some(text) = dt.and_then(|d| d.format(&Rfc3339).ok()) {
            row[f] = json!(text);
        }
    }
    if let Some(r) = reaction {
        row["reaction"] = json!(r);
    }
    if let Some(d) = disposition {
        row["disposition_id"] = json!(d);
    }
    let received = explicitly_received(&raw, row["acknowledged_at"].is_string());
    let addressed = raw == "addressed" || !row["addressed_at"].is_null();
    let state = match raw.as_str() {
        "addressed" | "acknowledged" => "acknowledged",
        "fenced" | "quarantined" | "delivered" => raw.as_str(),
        _ => "queued",
    };
    row["timeline"] = json!(build_timeline(&row, &receipts));
    row["explicitly_received"] = json!(received);
    row["addressed"] = json!(addressed);
    row["state"] = json!(state);
    row["route_receipts"] = json!(receipts);
    row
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
