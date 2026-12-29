use super::*;
use checklist_domain::communication::inbox_query::format_delivery_row;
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

fn format_unix(secs: i64) -> Option<String> {
    OffsetDateTime::from_unix_timestamp(secs)
        .ok()
        .and_then(|d| d.format(&Rfc3339).ok())
}

fn fmt((row, transport, history, reaction, disposition): Row) -> Value {
    let receipt = transport.as_ref().and_then(route_receipt);
    format_delivery_row(
        row,
        (transport.as_ref(), history.as_ref()),
        (reaction, disposition),
        receipt,
        format_unix,
    )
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
