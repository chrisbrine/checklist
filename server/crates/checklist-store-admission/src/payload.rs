use checklist_store_core::Error;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

const MAX_RECEIPT_BYTES: usize = 16 * 1024 * 1024;
const PART_BYTES: usize = 256 * 1024;

#[derive(Debug, PartialEq)]
pub enum ReceiptBody {
    Inline(Value),
    Payload(Uuid),
}

impl ReceiptBody {
    pub fn split(&self) -> (Option<&Value>, Option<Uuid>) {
        match self {
            Self::Inline(value) => (Some(value), None),
            Self::Payload(id) => (None, Some(*id)),
        }
    }
}

pub async fn read_receipt_payload(db: &mut PgConnection, id: Uuid) -> Result<Value, Error> {
    let raw = read_raw_receipt_payload(db, id).await?;
    serde_json::from_str(raw.get()).map_err(|_| Error::Conflict)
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
    use futures_util::TryStreamExt;
    let mut rows = sqlx::query_as::<_, (i32, Vec<u8>)>(
        "SELECT ordinal,data FROM checklist.payload_parts
        WHERE payload_id=$1 ORDER BY ordinal LIMIT $2",
    )
    .bind(id)
    .bind(i64::from(count) + 1)
    .fetch(db);
    let mut ordinal = 0;
    let mut bytes = Vec::with_capacity(size as usize);
    while let Some((position, part)) = rows.try_next().await? {
        if position != ordinal || bytes.len().saturating_add(part.len()) > size as usize {
            return Err(Error::Conflict);
        }
        bytes.extend_from_slice(&part);
        ordinal += 1;
    }
    if ordinal != count {
        return Err(Error::Conflict);
    }
    if bytes.len() != size as usize
        || ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref() != digest
    {
        return Err(Error::Conflict);
    }
    serde_json::value::RawValue::from_string(String::from_utf8(bytes).map_err(|_| Error::Conflict)?)
        .map_err(|_| Error::Conflict)
}

/// Use the existing payload table for exact UTF-8 text and excess inline JSON.
pub async fn body_for_storage(db: &mut PgConnection, value: &Value) -> Result<ReceiptBody, Error> {
    let bytes = serde_json::to_vec(value).map_err(|_| Error::InvalidInput)?;
    if bytes.len() < PART_BYTES / 2 && !bytes.windows(6).any(|w| w == b"\\u0000") {
        return Ok(ReceiptBody::Inline(value.clone()));
    }
    Ok(ReceiptBody::Payload(save_payload(db, &bytes).await?))
}

pub fn save_payload<'a>(
    db: &'a mut PgConnection,
    bytes: &'a [u8],
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Uuid, Error>> + Send + 'a>> {
    Box::pin(async move {
        if bytes.len() > 16 * 1024 * 1024 {
            return Err(Error::InvalidInput);
        }
        let payload = Uuid::new_v4();
        let hash = ring::digest::digest(&ring::digest::SHA256, bytes);
        sqlx::query(
            "INSERT INTO checklist.payloads(id,bytes,sha256,part_count) VALUES($1,$2,$3,$4)",
        )
        .bind(payload)
        .bind(bytes.len() as i64)
        .bind(hash.as_ref())
        .bind(bytes.len().div_ceil(PART_BYTES) as i32)
        .execute(&mut *db)
        .await?;
        let (ordinals, parts): (Vec<i32>, Vec<&[u8]>) = bytes
            .chunks(PART_BYTES)
            .enumerate()
            .map(|(index, chunk)| (index as i32, chunk))
            .unzip();
        sqlx::query(
            "INSERT INTO checklist.payload_parts(payload_id,ordinal,data)
             SELECT $1,u.ordinal,u.data FROM unnest($2::int4[],$3::bytea[]) AS u(ordinal,data)",
        )
        .bind(payload)
        .bind(&ordinals)
        .bind(&parts)
        .execute(&mut *db)
        .await?;
        Ok(payload)
    })
}

pub struct PayloadBinding<'a> {
    pub principal: &'a str,
    pub command_id: &'a str,
    pub project: Option<&'a str>,
    pub method: &'a str,
    pub operation_id: Option<Uuid>,
}

pub async fn read_live_command_payload(
    db: &mut PgConnection,
    binding: PayloadBinding<'_>,
    payload: Uuid,
) -> Result<Value, Error> {
    let current: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM checklist.commands c
         WHERE c.principal=$1 AND c.project_id IS NOT DISTINCT FROM $3 AND c.payload_id=$5
           AND c.state IN ('succeeded','failed')
           AND ((c.command_id=$2 AND c.method=$4) OR EXISTS(
                SELECT FROM checklist.operations o WHERE o.id=$6 AND o.principal=c.principal
                  AND o.command_id=$2 AND o.project_id IS NOT DISTINCT FROM c.project_id
                  AND o.method=$4 AND o.error_command_id=c.command_id AND o.state='failed'))
           AND (c.replay_until IS NULL OR c.replay_until > clock_timestamp() OR c.protected_refcount>0))",
    )
    .bind(binding.principal)
    .bind(binding.command_id)
    .bind(binding.project)
    .bind(binding.method)
    .bind(payload)
    .bind(binding.operation_id)
    .fetch_one(&mut *db)
    .await?;
    if !current {
        return Err(Error::ResultExpired);
    }
    read_receipt_payload(db, payload).await
}

pub async fn read_live_message_payload(
    db: &mut PgConnection,
    principal: &str,
    project: &str,
    command_id: &str,
    payload: Uuid,
) -> Result<Box<serde_json::value::RawValue>, Error> {
    let valid: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.commands WHERE principal=$1 AND command_id=$2
           AND project_id=$3 AND method='message_send' AND state='succeeded' AND payload_id=$4
           AND (protected_refcount>0 OR replay_until>clock_timestamp()))",
    )
    .bind(principal)
    .bind(command_id)
    .bind(project)
    .bind(payload)
    .fetch_one(&mut *db)
    .await?;
    if !valid {
        return Err(Error::ResultExpired);
    }
    read_raw_receipt_payload(db, payload).await
}
