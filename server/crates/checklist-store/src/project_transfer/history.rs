use crate::{Error, projects::read_receipt_payload};
use checklist_domain::project_transfer::{Bundle, HISTORICAL, MAX_DOCUMENT, sha256};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

const PART: usize = 256 * 1024;

pub async fn write_value(db: &mut PgConnection, value: &Value) -> Result<Uuid, Error> {
    let bytes = serde_json::to_vec(value).map_err(|_| Error::InvalidInput)?;
    write(db, &bytes).await
}

async fn write(db: &mut PgConnection, bytes: &[u8]) -> Result<Uuid, Error> {
    if bytes.len() > MAX_DOCUMENT {
        return Err(Error::InvalidInput);
    }
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO checklist.payloads(id,bytes,sha256,part_count) VALUES($1,$2,sha256($3),$4)",
    )
    .bind(id)
    .bind(bytes.len() as i64)
    .bind(bytes)
    .bind(bytes.len().div_ceil(PART) as i32)
    .execute(&mut *db)
    .await?;
    for (part, bytes) in bytes.chunks(PART).enumerate() {
        sqlx::query(
            "INSERT INTO checklist.payload_parts(payload_id,ordinal,data) VALUES($1,$2,$3)",
        )
        .bind(id)
        .bind(part as i32)
        .bind(bytes)
        .execute(&mut *db)
        .await?;
    }
    Ok(id)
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

pub async fn rows(
    db: &mut PgConnection,
    project: &str,
    receipt: Option<&str>,
) -> Result<Vec<Value>, Error> {
    let mut results = Vec::new();
    let mut bytes = 0;
    let mut after = None::<(String, String)>;
    let mut inspected = None::<(String, bool)>;
    loop {
        let rows: Vec<(Value, Value, Option<Uuid>, Option<Uuid>)> = sqlx::query_as(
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
        .bind(after.as_ref().map(|row| row.0.as_str()))
        .bind(after.as_ref().map(|row| row.1.as_str()))
        .fetch_all(&mut *db)
        .await?;
        if rows.is_empty() {
            break;
        }
        for (mut record, details, payload_id, receipt_payload) in rows {
            let id = record["import_receipt_id"]
                .as_str()
                .ok_or(Error::Conflict)?;
            let row = record["id"].as_str().ok_or(Error::Conflict)?;
            after = Some((id.to_owned(), row.to_owned()));
            if inspected.as_ref().is_none_or(|(prior, _)| prior != id) {
                let readable = match receipt_payload {
                    Some(payload) => {
                        let private = read_receipt_payload(db, payload).await?;
                        intact(db, project, &private).await?
                    }
                    None => true,
                };
                inspected = Some((id.to_owned(), readable));
            }
            if inspected.as_ref().is_some_and(|(_, readable)| !readable) {
                continue;
            }
            let payload = match payload_id {
                Some(id) => read_receipt_payload(db, id).await?,
                None => details["payload"].clone(),
            };
            bytes += serde_json::to_vec(&payload)
                .map_err(|_| Error::InvalidInput)?
                .len();
            if bytes > 2 * MAX_DOCUMENT || results.len() == 30_001 {
                return Err(Error::InvalidInput);
            }
            record["payload"] = payload;
            record["authority"] = json!(HISTORICAL);
            results.push((details["ordinal"].as_u64(), record));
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
