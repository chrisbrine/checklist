use super::{Admission, Fault, ROUND, id};
use crate::{Error, admission::ReceiptBody};
use serde_json::{Value, json};
use sqlx::PgConnection;
use time::OffsetDateTime;
use uuid::Uuid;

const PART_BYTES: usize = 256 * 1024;

#[derive(Clone)]
pub struct Record {
    pub family: &'static str,
    pub body: Value,
}

impl Record {
    pub fn id(&self) -> &str {
        self.body["id"].as_str().expect("record ID")
    }

    pub fn project(&self) -> &str {
        self.body["project_id"].as_str().expect("record project")
    }

    pub fn revision(&self) -> i64 {
        self.body["revision"].as_i64().expect("record revision")
    }

    pub fn reference(&self) -> Value {
        let mut reference = json!({"type":self.family,"id":self.id()});
        if !matches!(
            self.family,
            super::TYPE | super::ROUND | super::ITEM | super::ATTENTION
        ) {
            reference["revision"] = json!(self.revision());
        }
        reference
    }

    pub fn append_reference(&mut self, record: &Record) -> Result<(), Fault> {
        self.body["record_references"]
            .as_array_mut()
            .ok_or(Error::Conflict)?
            .push(record.reference());
        Ok(())
    }
}

pub(super) fn new_record(
    family: &'static str,
    project: &str,
    mut body: Value,
    refs: Vec<Value>,
    auth: &Admission,
) -> Record {
    body["id"] = json!(Uuid::new_v4());
    body["project_id"] = json!(project);
    body["revision"] = json!(1);
    body["origin"] = json!(if auth.owner { "human_ui" } else { "agent" });
    body["author"] = json!(auth.principal);
    body["author_session_id"] = json!(if auth.owner { "human" } else { &auth.issuer });
    body["created_at"] = json!(timestamp());
    body["record_references"] = json!(refs);
    Record { family, body }
}

pub(super) fn timestamp() -> String {
    let t = OffsetDateTime::now_utc();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:06}Z",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second(),
        t.microsecond()
    )
}

// The typed identity and indexed relations win over any duplicates in the retained body.
const SELECT: &str = "SELECT jsonb_build_object(
    'id',id,'project_id',project_id,'revision',revision,'type_id',type_id,
    'round_id',round_id,'item_id',item_id,'task_id',task_id,'state',state
), details, payload_id FROM checklist.media_records";

pub(super) type Row = (Value, Value, Option<Uuid>);

pub(super) async fn decode(
    db: &mut PgConnection,
    family: &'static str,
    (columns, details, payload): Row,
) -> Result<Record, Fault> {
    let mut body = match payload {
        Some(payload) => crate::projects::read_receipt_payload(db, payload).await?,
        None => details,
    };
    let fields = body.as_object_mut().ok_or(Error::Conflict)?;
    for (key, value) in columns.as_object().ok_or(Error::Conflict)? {
        if fields.get(key).is_some_and(|stored| stored != value) {
            return Err(Fault::rule("CANONICAL_RECORD_INVALID"));
        }
        if !value.is_null() {
            fields.insert(key.clone(), value.clone());
        }
    }
    if !fields.contains_key("created_at") {
        return Err(Fault::rule("CANONICAL_RECORD_INVALID"));
    }
    Ok(Record { family, body })
}

pub async fn get_record(
    db: &mut PgConnection,
    project: &str,
    family: &'static str,
    row_id: &str,
) -> Result<Record, Fault> {
    let row = sqlx::query_file!("src/media_authoring/get.sql", project, family, row_id)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::NotFound)?;
    decode(db, family, (row.identity, row.details, row.payload_id)).await
}

pub(super) async fn child(
    db: &mut PgConnection,
    project: &str,
    family: &'static str,
    row_id: &str,
    relation: &str,
    parent: &str,
) -> Result<Record, Fault> {
    let record = get_record(db, project, family, row_id).await?;
    if record.body[relation] != parent {
        return Err(Error::NotFound.into());
    }
    Ok(record)
}

pub(super) async fn from_arg(
    db: &mut PgConnection,
    project: &str,
    family: &'static str,
    arg: &Value,
) -> Result<Record, Fault> {
    get_record(db, project, family, id(arg)?).await
}

pub(super) fn required<'a>(record: &'a Value, field: &str) -> Result<&'a str, Fault> {
    record[field]
        .as_str()
        .ok_or_else(|| Fault::rule("CANONICAL_RECORD_INVALID"))
}

pub(super) fn select() -> &'static str {
    SELECT
}

/// Use the existing payload table for exact UTF-8 text and excess inline JSON.
pub(crate) async fn body_for_storage(
    db: &mut PgConnection,
    value: &Value,
) -> Result<ReceiptBody, Error> {
    let bytes = serde_json::to_vec(value).map_err(|_| Error::InvalidInput)?;
    if bytes.len() < PART_BYTES / 2 && !bytes.windows(6).any(|w| w == b"\\u0000") {
        return Ok(ReceiptBody::Inline(value.clone()));
    }
    Ok(ReceiptBody::Payload(save_payload(db, &bytes).await?))
}

pub(crate) async fn save_payload(db: &mut PgConnection, bytes: &[u8]) -> Result<Uuid, Error> {
    if bytes.len() > 16 * 1024 * 1024 {
        return Err(Error::InvalidInput);
    }
    let payload = Uuid::new_v4();
    let hash = ring::digest::digest(&ring::digest::SHA256, bytes);
    sqlx::query("INSERT INTO checklist.payloads(id,bytes,sha256,part_count) VALUES($1,$2,$3,$4)")
        .bind(payload)
        .bind(bytes.len() as i64)
        .bind(hash.as_ref())
        .bind(bytes.len().div_ceil(PART_BYTES) as i32)
        .execute(&mut *db)
        .await?;
    for (index, chunk) in bytes.chunks(PART_BYTES).enumerate() {
        sqlx::query(
            "INSERT INTO checklist.payload_parts(payload_id,ordinal,data) VALUES($1,$2,$3)",
        )
        .bind(payload)
        .bind(index as i32)
        .bind(chunk)
        .execute(&mut *db)
        .await?;
    }
    Ok(payload)
}

async fn divide(db: &mut PgConnection, record: &Record) -> Result<(Value, Option<Uuid>), Fault> {
    Ok(match body_for_storage(db, &record.body).await? {
        ReceiptBody::Inline(inline) => (inline, None),
        ReceiptBody::Payload(payload) => {
            // Keep the bounded list/index fields available even for a large record.
            let mut index = super::pick(
                &record.body,
                &[
                    "title",
                    "enabled",
                    "starter_id",
                    "kind",
                    "type_revision_id",
                    "publication_ready",
                    "instruction_id",
                    "draft_target_id",
                    "manifest_id",
                    "page_count",
                    "last_decision_id",
                    "stale_predecessor_decision_id",
                    "order",
                    "created_at",
                    "review_basis_signature",
                    "published_from_target_id",
                    "target_id",
                    "target_phase",
                    "disposition",
                    "proposed_type_revision_id",
                ],
            );
            if let Some(metadata) = record.body.get("metadata") {
                let bytes = serde_json::to_vec(metadata).map_err(|_| Error::InvalidInput)?;
                if !bytes.windows(6).any(|w| w == b"\\u0000") {
                    index["metadata"] = metadata.clone();
                }
            }
            (index, Some(payload))
        }
    })
}

/// Mutable parents and immutable evidence share the contracted table.
/// The proof comes from the caller's signed admission, never from the body.
pub async fn insert_record(
    db: &mut PgConnection,
    record: &Record,
    proof: Option<Uuid>,
) -> Result<(), Fault> {
    let (body, payload) = divide(db, record).await?;
    let r = &record.body;
    sqlx::query("INSERT INTO checklist.media_records
       (project_id,id,revision,family,type_id,round_id,item_id,task_id,state,origin,owner_proof_id,authored_at,details,payload_id)
       VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12::text::timestamptz,$13,$14)")
        .bind(record.project()).bind(record.id()).bind(record.revision()).bind(record.family)
        .bind(r["type_id"].as_str()).bind(r["round_id"].as_str()).bind(r["item_id"].as_str())
        .bind(r["task_id"].as_str()).bind(r["state"].as_str())
        .bind(if proof.is_some() { Some("owner_verified") } else { r["origin"].as_str() })
        .bind(proof).bind(required(r,"created_at")?).bind(body).bind(payload)
        .execute(db).await?;
    Ok(())
}

pub async fn replace_head(db: &mut PgConnection, record: &mut Record) -> Result<(), Fault> {
    let previous = record.revision();
    record.body["revision"] = json!(previous.checked_add(1).ok_or(Error::Conflict)?);
    record.body["updated_at"] = json!(timestamp());
    let (body, payload) = divide(db, record).await?;
    let result = sqlx::query("UPDATE checklist.media_records SET revision=$5, task_id=$6, state=$7, details=$8, payload_id=$9
        WHERE project_id=$1 AND id=$2 AND family=$3 AND revision=$4")
        .bind(record.project()).bind(record.id()).bind(record.family).bind(previous)
        .bind(record.revision()).bind(record.body["task_id"].as_str()).bind(record.body["state"].as_str())
        .bind(body).bind(payload).execute(db).await?;
    if result.rows_affected() != 1 {
        return Err(Fault::rule("REVISION_CONFLICT"));
    }
    Ok(())
}

pub(super) async fn visible_round(
    db: &mut PgConnection,
    project: &str,
    round: &Value,
) -> Result<Record, Fault> {
    from_arg(db, project, ROUND, round).await
}
