mod apply;

use super::{Fault, MAX_ROW_BYTES, MAX_ROWS, rule};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgConnection;

pub(super) use apply::{apply_attachments, apply_records};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize, sqlx::Type)]
#[repr(i32)]
pub(super) enum Family {
    Hold = 0,
    Import = 1,
    Owner = 2,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize, sqlx::FromRow)]
pub(super) struct Record {
    pub(super) id: String,
    pub(super) family: Family,
    pub(super) bytes: i64,
    pub(super) witness: Vec<u8>,
    pub(super) paired_attachment: Option<String>,
}

impl Record {
    pub(super) fn record_type(&self) -> &'static str {
        match self.family {
            Family::Hold => "storage_hold",
            Family::Import | Family::Owner => "storage_job",
        }
    }
}

#[derive(Debug, Deserialize, PartialEq, Serialize, sqlx::FromRow)]
pub(super) struct Attachment {
    pub(super) id: String,
    pub(super) task_id: Option<String>,
    pub(super) task_key: Option<String>,
    pub(super) category: Option<String>,
    pub(super) bytes: i64,
    pub(super) witness: Vec<u8>,
    pub(super) owner_id: Option<String>,
    pub(super) owner_kind: Option<String>,
    pub(super) import_id: Option<String>,
    pub(super) reciprocal: Option<String>,
    pub(super) reciprocal_witness: Option<Vec<u8>>,
    marker_unproved: bool,
    pub(super) borrowed: bool,
}

#[derive(Debug, PartialEq)]
pub(super) struct Inventory {
    pub(super) records: Vec<Record>,
    pub(super) attachments: Vec<Attachment>,
}

impl Inventory {
    pub(super) fn ids(&self) -> impl Iterator<Item = &str> {
        self.records.iter().map(|record| record.id.as_str()).chain(
            self.attachments
                .iter()
                .filter(|row| row.task_id.is_none() && !row.borrowed)
                .map(|row| row.id.as_str()),
        )
    }

    pub(super) fn hold_ids(&self) -> Vec<&str> {
        self.records
            .iter()
            .filter(|record| record.family == Family::Hold)
            .map(|record| record.id.as_str())
            .collect()
    }

    pub(super) fn import_ids(&self) -> Vec<&str> {
        self.records
            .iter()
            .filter(|record| record.family == Family::Import)
            .map(|record| record.id.as_str())
            .collect()
    }

    pub(super) fn removed_attachment_ids(&self) -> Vec<&str> {
        self.attachments
            .iter()
            .filter(|row| row.task_id.is_none() && !row.borrowed)
            .map(|row| row.id.as_str())
            .collect()
    }

    pub(super) fn kept_attachment_ids(&self) -> Vec<&str> {
        self.attachments
            .iter()
            .filter(|row| row.task_id.is_some() || row.borrowed)
            .map(|row| row.id.as_str())
            .collect()
    }
}

pub(super) async fn inventory(
    db: &mut PgConnection,
    project: &str,
    round: &str,
    media_ids: &[&str],
) -> Result<Inventory, Fault> {
    let owner_ids = attachment_owner_ids(db, project, media_ids).await?;
    let owner_ids: Vec<&str> = owner_ids.iter().map(String::as_str).collect();
    let records = sqlx::query_as::<_, Record>(
        "SELECT id,family,sha256(convert_to(doc::text,'UTF8')) AS witness,
                octet_length(doc::text)::bigint AS bytes,paired_attachment
         FROM (
           SELECT h.id::text,0 AS family,to_jsonb(h) AS doc,NULL::text AS paired_attachment
           FROM checklist.storage_holds h WHERE h.project_id=$1 AND h.kind='media_reference'
               AND COALESCE(h.owner_reference_id,h.details->>'owner_id')=ANY($2)
           UNION ALL
           SELECT j.id::text,1,to_jsonb(j),a.id::text
           FROM checklist.storage_jobs j LEFT JOIN checklist.attachments a ON a.project_id=$1
               AND a.id=j.details->>'attachment_id' AND a.task_id IS NULL
               AND a.details->>'storage_job_id'=j.id
           WHERE j.project_id=$1 AND j.kind='attachment_import'
               AND j.details->>'attachment_owner_id'=ANY($2)
           UNION ALL
           SELECT j.id::text,2,to_jsonb(j),NULL::text
           FROM checklist.storage_jobs j WHERE j.project_id=$1 AND j.id=ANY($2)
         ) owned ORDER BY family,id LIMIT $3",
    )
    .bind(project)
    .bind(&owner_ids)
    .bind(MAX_ROWS + 1)
    .fetch_all(&mut *db)
    .await?;
    let imports = records
        .iter()
        .filter(|row| row.family == Family::Import)
        .map(|row| row.id.as_str())
        .collect::<Vec<_>>();
    let attachments = sqlx::query_as::<_, Attachment>(include_str!("capture_attachments.sql"))
        .bind(project)
        .bind(round)
        .bind(media_ids)
        .bind(&owner_ids)
        .bind(&imports)
        .bind(MAX_ROWS + 1)
        .fetch_all(db)
        .await?;
    if (records.len() + attachments.len()) as i64 > MAX_ROWS
        || records.iter().any(|row| row.bytes > MAX_ROW_BYTES)
        || attachments.iter().any(|row| row.bytes > MAX_ROW_BYTES)
    {
        return Err(rule("CLEANUP_INVENTORY_LIMIT"));
    }
    Ok(Inventory { records, attachments })
}

pub(super) fn check_attachments(inventory: &Inventory) -> Result<(), Fault> {
    if let Some(attachment) = inventory.attachments.iter().find(|row| {
        row.marker_unproved
            || (!row.borrowed
                && row.task_id.is_some()
                && !matches!(row.category.as_deref(), Some("done" | "canceled")))
    }) {
        return Err(Fault::Rule(
            "MEDIA_ROUND_REFERENCED",
            json!({"record_type":"attachment","record_id":attachment.id,"task_id":attachment.task_id}),
        ));
    }
    Ok(())
}

pub(super) async fn waiting_import(
    db: &mut PgConnection,
    project: &str,
    ids: &[&str],
) -> Result<bool, Fault> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.storage_jobs WHERE project_id=$1 AND id=ANY($2)
           AND kind='attachment_import' AND state IN ('committed','repair_required'))",
    )
    .bind(project)
    .bind(ids)
    .fetch_one(db)
    .await?)
}

async fn attachment_owner_ids(
    db: &mut PgConnection,
    project: &str,
    media_ids: &[&str],
) -> Result<Vec<String>, Fault> {
    let owners: Vec<(String, bool)> = sqlx::query_as(
        "WITH owned_media AS MATERIALIZED (
             SELECT COALESCE(checklist.retention_receipt_payload(payload_id),details::jsonb) AS doc
             FROM checklist.media_records WHERE project_id=$1 AND id=ANY($2)
         ), anchors AS MATERIALIZED (
             SELECT DISTINCT doc->>'attachment_owner_id' AS id
             FROM owned_media WHERE jsonb_typeof(doc->'attachment_owner_id')='string'
         )
         SELECT a.id,j.id IS NOT NULL AS present FROM anchors a
         LEFT JOIN checklist.storage_jobs j ON j.project_id=$1 AND j.id=a.id
             AND j.kind='media_attachment_owner'
         WHERE NOT EXISTS (
             SELECT FROM checklist.media_records m WHERE m.project_id=$1
                 AND m.family IN ('media_intake','media_item_target')
                 AND NOT (m.id=ANY($2)) AND m.state IS DISTINCT FROM 'tombstone'
                 AND COALESCE(checklist.retention_receipt_payload(m.payload_id),m.details::jsonb)->>'attachment_owner_id'=a.id)
         ORDER BY a.id LIMIT $3",
    )
    .bind(project)
    .bind(media_ids)
    .bind(MAX_ROWS + 1)
    .fetch_all(&mut *db)
    .await?;
    if owners.len() as i64 > MAX_ROWS {
        return Err(rule("CLEANUP_INVENTORY_LIMIT"));
    }
    if owners.iter().any(|(_, present)| !present) {
        return Err(rule("MEDIA_CAPTURE_INCOMPLETE"));
    }
    Ok(owners.into_iter().map(|(id, _)| id).collect())
}
