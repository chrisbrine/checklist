//! Bounded receipt payload reads shared by admission and ticket batch undo.

use crate::Error;
use futures_util::TryStreamExt;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

const MAX_RECEIPT_BYTES: usize = 16 * 1024 * 1024;

pub async fn read_receipt_payload(db: &mut PgConnection, id: Uuid) -> Result<Value, Error> {
    let raw = read_raw_receipt_payload(db, id).await?;
    serde_json::from_str(raw.get()).map_err(|_| Error::Conflict)
}

async fn collect_payload_parts(
    db: &mut PgConnection,
    id: Uuid,
    size: usize,
    count: i32,
) -> Result<Vec<u8>, Error> {
    let mut rows = sqlx::query_as::<_, (i32, Vec<u8>)>(
        "SELECT ordinal,data FROM checklist.payload_parts
        WHERE payload_id=$1 ORDER BY ordinal LIMIT $2",
    )
    .bind(id)
    .bind(i64::from(count) + 1)
    .fetch(db);
    let mut ordinal = 0;
    let mut bytes = Vec::with_capacity(size);
    while let Some((position, part)) = rows.try_next().await? {
        if position != ordinal || bytes.len().saturating_add(part.len()) > size {
            return Err(Error::Conflict);
        }
        bytes.extend_from_slice(&part);
        ordinal += 1;
    }
    if ordinal != count || bytes.len() != size {
        return Err(Error::Conflict);
    }
    Ok(bytes)
}

pub async fn read_raw_receipt_payload(
    db: &mut PgConnection,
    id: Uuid,
) -> Result<Box<serde_json::value::RawValue>, Error> {
    let (size, digest, count): (i64, Vec<u8>, i32) = sqlx::query_as(
        "SELECT bytes::bigint,sha256::bytea,part_count FROM checklist.payloads WHERE id=$1",
    )
    .bind(id)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::ResultExpired)?;
    if !(1..=MAX_RECEIPT_BYTES as i64).contains(&size) || !(1..=64).contains(&count) {
        return Err(Error::Conflict);
    }
    let bytes = collect_payload_parts(db, id, size as usize, count).await?;
    if ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref() != digest {
        return Err(Error::Conflict);
    }
    serde_json::value::RawValue::from_string(String::from_utf8(bytes).map_err(|_| Error::Conflict)?)
        .map_err(|_| Error::Conflict)
}
