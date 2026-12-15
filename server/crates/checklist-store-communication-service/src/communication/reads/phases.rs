use super::*;
use std::sync::OnceLock;

static DELIVERIES_SQL: OnceLock<String> = OnceLock::new();

/// The delivery query with `DELIVERY_FIELDS` expanded once.
fn deliveries_sql() -> &'static str {
    DELIVERIES_SQL.get_or_init(|| {
        format!(
            "SELECT {DELIVERY_FIELDS},d.details->'transport_receipt' FROM checklist.deliveries d
        WHERE d.project_id=$1 AND d.message_id=$2 ORDER BY d.storage_order"
        )
    })
}

pub(super) async fn deliveries(
    db: &mut PgConnection,
    project: &str,
    id: &str,
) -> Result<Vec<Value>, ReadError> {
    let rows: Vec<(Value, Option<Value>)> = sqlx::query_as(deliveries_sql())
        .bind(project)
        .bind(id)
        .fetch_all(db)
        .await?;
    let mut deliveries = Vec::with_capacity(rows.len());
    for (mut row, transport) in rows {
        if let Some(public) = transport.as_ref().and_then(route_receipt) {
            row["route_receipt"] = public;
        }
        let state = match row["state"].as_str() {
            Some("addressed" | "acknowledged") => "acknowledged",
            Some("fenced") => "fenced",
            Some("quarantined") => "quarantined",
            Some("delivered") => "delivered",
            _ => "queued",
        };
        row["state"] = json!(state);
        deliveries.push(row);
    }
    Ok(deliveries)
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
