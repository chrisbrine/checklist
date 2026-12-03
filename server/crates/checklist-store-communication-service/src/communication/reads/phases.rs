use super::*;
pub(super) async fn deliveries(
    db: &mut PgConnection,
    project: &str,
    id: &str,
) -> Result<Vec<Value>, ReadError> {
    let query = format!(
        "SELECT {DELIVERY_FIELDS},d.details->'transport_receipt' FROM checklist.deliveries d
        WHERE d.project_id=$1 AND d.message_id=$2 ORDER BY d.storage_order"
    );
    let rows: Vec<(Value, Option<Value>)> = sqlx::query_as(sqlx::AssertSqlSafe(query))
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
