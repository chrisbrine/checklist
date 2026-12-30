use checklist_domain::project_transfer::{Bundle, HISTORICAL, MAX_DOCUMENT, sha256};
use checklist_store_admission::{read_receipt_payload, save_payload};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub async fn write_value(db: &mut PgConnection, value: &Value) -> Result<Uuid, Error> {
    let bytes = serde_json::to_vec(value).map_err(|_| Error::InvalidInput)?;
    write(db, &bytes).await
}

async fn write(db: &mut PgConnection, bytes: &[u8]) -> Result<Uuid, Error> {
    if bytes.len() > MAX_DOCUMENT {
        return Err(Error::InvalidInput);
    }
    save_payload(db, bytes).await
}

pub async fn archive(
    db: &mut PgConnection,
    project: &str,
    receipt: &str,
    namespace: &str,
    bundle: &Bundle,
) -> Result<(), Error> {
    let rows = bundle
        .entries
        .iter()
        .map(|row| (row.family.as_str(), row.id.as_str(), &row.payload));
    for (ordinal, (family, source, value)) in rows
        .chain(std::iter::once(("envelope", "/", &bundle.document)))
        .enumerate()
    {
        let bytes = serde_json::to_vec(value).map_err(|_| Error::InvalidInput)?;
        let meta = json!({"authority":HISTORICAL,"ordinal":ordinal});
        // Leave room for PostgreSQL's JSONB text representation even when
        // the compact wire representation would nearly fit small_json.
        let (details, payload_id) = if bytes.len() < 64 * 1024 {
            (
                json!({"authority":HISTORICAL,"ordinal":ordinal,"payload":value}),
                None,
            )
        } else {
            (meta, Some(write(db, &bytes).await?))
        };
        sqlx::query(
            "INSERT INTO checklist.import_records
             (project_id,id,revision,import_receipt_id,source_namespace,source_family,source_id,source_digest,details,payload_id)
             VALUES($1,$2,1,$3,$4,$5,$6,decode($7,'hex'),$8,$9)",
        )
        .bind(project)
        .bind(Uuid::new_v4().to_string())
        .bind(receipt)
        .bind(namespace)
        .bind(family)
        .bind(source)
        .bind(sha256(&bytes))
        .bind(details)
        .bind(payload_id)
        .execute(&mut *db)
        .await?;
    }
    Ok(())
}

#[derive(Default)]
struct HistoryCursor {
    after: Option<(String, String)>,
    inspected: Option<(String, bool)>,
    bytes: usize,
}

pub async fn rows(
    db: &mut PgConnection,
    project: &str,
    receipt: Option<&str>,
) -> Result<Vec<Value>, Error> {
    let mut results = Vec::new();
    let mut cursor = HistoryCursor::default();
    loop {
        let rows = history_page(db, project, receipt, cursor.after.as_ref()).await?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            append_history_row(db, project, row, &mut cursor, &mut results).await?;
        }
    }
    results.sort_by(|left, right| {
        left.1["import_receipt_id"]
            .as_str()
            .cmp(&right.1["import_receipt_id"].as_str())
            .then_with(|| left.0.unwrap_or(u64::MAX).cmp(&right.0.unwrap_or(u64::MAX)))
    });
    Ok(results.into_iter().map(|(_, row)| row).collect())
}

async fn append_history_row(
    db: &mut PgConnection,
    project: &str,
    (mut record, details, payload_id, receipt_payload): (Value, Value, Option<Uuid>, Option<Uuid>),
    cursor: &mut HistoryCursor,
    results: &mut Vec<(Option<u64>, Value)>,
) -> Result<(), Error> {
    let id = record["import_receipt_id"]
        .as_str()
        .ok_or(Error::Conflict)?;
    let row = record["id"].as_str().ok_or(Error::Conflict)?;
    cursor.after = Some((id.to_owned(), row.to_owned()));
    if cursor
        .inspected
        .as_ref()
        .is_none_or(|(prior, _)| prior != id)
    {
        let readable = recorded_receipt_is_intact(db, project, receipt_payload).await?;
        cursor.inspected = Some((id.to_owned(), readable));
    }
    if cursor
        .inspected
        .as_ref()
        .is_some_and(|(_, readable)| !readable)
    {
        return Ok(());
    }
    let payload = match payload_id {
        Some(id) => read_receipt_payload(db, id).await?,
        None => details["payload"].clone(),
    };
    cursor.bytes += serde_json::to_vec(&payload)
        .map_err(|_| Error::InvalidInput)?
        .len();
    if cursor.bytes > 2 * MAX_DOCUMENT || results.len() == 30_001 {
        return Err(Error::InvalidInput);
    }
    record["payload"] = payload;
    record["authority"] = json!(HISTORICAL);
    results.push((details["ordinal"].as_u64(), record));
    Ok(())
}

async fn recorded_receipt_is_intact(
    db: &mut PgConnection,
    project: &str,
    payload: Option<Uuid>,
) -> Result<bool, Error> {
    let Some(payload) = payload else {
        return Ok(true);
    };
    let private = read_receipt_payload(db, payload).await?;
    intact(db, project, &private).await
}

type HistoryRow = (Value, Value, Option<Uuid>, Option<Uuid>);

async fn history_page(
    db: &mut PgConnection,
    project: &str,
    receipt: Option<&str>,
    after: Option<&(String, String)>,
) -> Result<Vec<HistoryRow>, Error> {
    Ok(sqlx::query_as(
            "SELECT jsonb_build_object('id',r.id,'project_id',r.project_id,'revision',r.revision,
                'import_receipt_id',r.import_receipt_id,'source_namespace',r.source_namespace,
                'source_family',r.source_family,'source_id',r.source_id,'source_digest',encode(r.source_digest,'hex')),
                r.details,r.payload_id,w.payload_id
             FROM checklist.import_records r JOIN checklist.workflow_records w
                 ON (w.project_id,w.id,w.family)=(r.project_id,r.import_receipt_id,r.receipt_family)
             WHERE r.project_id=$1 AND ($2::text IS NULL OR r.import_receipt_id=$2)
               AND ($3::text IS NULL OR (r.import_receipt_id,r.id)>($3,$4))
             ORDER BY r.import_receipt_id,r.id LIMIT 64",
        )
        .bind(project)
        .bind(receipt)
        .bind(after.map(|row| row.0.as_str()))
        .bind(after.map(|row| row.1.as_str()))
        .fetch_all(db)
        .await?)
}

pub async fn remove(db: &mut PgConnection, project: &str, receipt: &str) -> Result<(), Error> {
    let payload_ids: Vec<Uuid> = sqlx::query_scalar::<_, Option<Uuid>>(
        "DELETE FROM checklist.import_records WHERE project_id=$1 AND import_receipt_id=$2
         RETURNING payload_id",
    )
    .bind(project)
    .bind(receipt)
    .fetch_all(&mut *db)
    .await?
    .into_iter()
    .flatten()
    .collect();
    sqlx::query("DELETE FROM checklist.payloads WHERE id=ANY($1)")
        .bind(payload_ids)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn receipt(db: &mut PgConnection, project: &str, id: &str) -> Result<Value, Error> {
    let (mut value, payload): (Value,Option<Uuid>) = sqlx::query_as(
        "SELECT (to_jsonb(w)-'details'-'payload_id') || details,payload_id
         FROM checklist.workflow_records w WHERE project_id=$1 AND id=$2 AND family='import_receipt'",
    )
    .bind(project).bind(id).fetch_optional(&mut *db).await?.ok_or(Error::NotFound)?;
    for field in ["post_digest", "import_event", "previous_project"] {
        value.as_object_mut().ok_or(Error::Conflict)?.remove(field);
    }
    if let Some(payload) = payload {
        let private = read_receipt_payload(db, payload).await?;
        if value["state"] == "committed" && !intact(db, project, &private).await? {
            value["history_state"] = json!("retired");
            value["records"] = json!([]);
            return Ok(value);
        }
        for field in ["diagnostics", "files"] {
            value[field] = private[field].clone();
        }
        let ids: Vec<&Value> = private["created"]
            .as_object()
            .into_iter()
            .flat_map(|map| map.values().filter_map(Value::as_array).flatten())
            .collect();
        value["created_ids"] = json!(ids);
    }
    value["records"] = json!(rows(db, project, Some(id)).await?);
    Ok(value)
}

/// Scope the receipt payload to the original imported ticket set. A tombstone
/// invalidates the whole source envelope because it contains copies of all rows.
async fn intact(db: &mut PgConnection, project: &str, private: &Value) -> Result<bool, Error> {
    let Some(tickets) = private["created"].get("tickets") else {
        return Ok(true);
    };
    let ids: Vec<String> = serde_json::from_value(tickets.clone()).map_err(|_| Error::Conflict)?;
    let found: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.tickets WHERE project_id=$1 AND id=ANY($2) AND NOT purged",
    )
    .bind(project)
    .bind(&ids)
    .fetch_one(db)
    .await?;
    Ok(found == ids.len() as i64)
}

/// Integration hook for permanent ticket purge, before its tombstone replaces
/// the ticket details. The enclosing purge owns both removal epochs. Keep the
/// namespace reserved, and retire every copy of its private envelope together.
pub async fn retire_for_purged_ticket(
    db: &mut PgConnection,
    project: &str,
    ticket: &str,
) -> Result<(), Error> {
    let receipt: Option<String> = sqlx::query_scalar::<_, Option<String>>(
        "SELECT details->>'import_receipt_id' FROM checklist.tickets WHERE project_id=$1 AND id=$2",
    )
    .bind(project)
    .bind(ticket)
    .fetch_optional(&mut *db)
    .await?
    .flatten();
    let Some(receipt) = receipt else {
        return Ok(());
    };
    let payload: Option<Uuid> = sqlx::query_scalar::<_, Option<Uuid>>(
        "SELECT payload_id FROM checklist.workflow_records
         WHERE project_id=$1 AND id=$2 AND family='import_receipt' FOR UPDATE",
    )
    .bind(project)
    .bind(&receipt)
    .fetch_optional(&mut *db)
    .await?
    .flatten();
    let Some(payload) = payload else {
        return Ok(());
    };
    remove(db, project, &receipt).await?;
    sqlx::query(
        "UPDATE checklist.workflow_records SET revision=revision+1,payload_id=NULL,
             details=(details-'post_digest'-'import_event')||jsonb_build_object('history_state','retired')
         WHERE project_id=$1 AND id=$2 AND family='import_receipt'",
    ).bind(project).bind(receipt).execute(&mut *db).await?;
    sqlx::query("DELETE FROM checklist.payloads WHERE id=$1")
        .bind(payload)
        .execute(db)
        .await?;
    Ok(())
}
