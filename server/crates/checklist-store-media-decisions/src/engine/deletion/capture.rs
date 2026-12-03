use super::{Fault, MAX_ROW_BYTES, MAX_ROWS, rule};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;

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
    witness: Vec<u8>,
    paired_attachment: Option<String>,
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
    witness: Vec<u8>,
    owner_id: Option<String>,
    owner_kind: Option<String>,
    import_id: Option<String>,
    pub(super) reciprocal: Option<String>,
    reciprocal_witness: Option<Vec<u8>>,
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
    Ok(Inventory {
        records,
        attachments,
    })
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
            json!({
                "record_type":"attachment","record_id":attachment.id,"task_id":attachment.task_id
            }),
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

pub(super) async fn apply_attachments(
    db: &mut PgConnection,
    project: &str,
    round: &str,
    attachments: &[Attachment],
) -> Result<Vec<(usize, Value)>, Fault> {
    let mut kept = Vec::new();
    for (index, attachment) in attachments.iter().enumerate() {
        if attachment.borrowed {
            continue;
        }
        if let (Some(task), Some(key)) = (&attachment.task_id, &attachment.task_key) {
            detach(db, project, round, attachment, task).await?;
            kept.push((
                index,
                json!({"attachment_id":attachment.id,"task_id":task,"task_key":key,
                "status":"kept","reason":"kept_with_ticket"}),
            ));
            continue;
        }
        if remove_attachment(db, project, attachment).await? != 1 {
            return Err(changed("attachment", &attachment.id));
        }
        if let (Some(id), Some(witness)) = (&attachment.reciprocal, &attachment.reciprocal_witness)
        {
            erase_job(db, project, id, witness, "attachment_import").await?;
        }
    }
    Ok(kept)
}

async fn detach(
    db: &mut PgConnection,
    project: &str,
    round: &str,
    attachment: &Attachment,
    task: &str,
) -> Result<(), Fault> {
    let found: bool = sqlx::query_scalar(
        "WITH target AS MATERIALIZED (
            SELECT id,details,
                COALESCE(details->>'attachment_owner_id'=$5,false) AS detach_owner,
                COALESCE(details->>'storage_job_id'=$7,false) AS detach_import,
                COALESCE(details->>'media_cleanup_round_id'=$3,false) AS detach_marker
            FROM checklist.attachments a0 WHERE project_id=$1 AND id=$2 AND task_id=$4
                AND EXISTS (SELECT FROM checklist.tickets t JOIN checklist.statuses s
                    ON (s.project_id,s.id)=(t.project_id,t.status_id)
                    WHERE (t.project_id,t.id)=(a0.project_id,a0.task_id) AND s.category IN ('done','canceled'))
            FOR UPDATE
         ), edited AS (
            UPDATE checklist.attachments a SET revision=a.revision+1,
                details=(target.details - ARRAY_REMOVE(ARRAY[
                    CASE WHEN detach_owner THEN 'attachment_owner_id' END,
                    CASE WHEN detach_owner THEN 'attachment_owner_kind' END,
                    CASE WHEN detach_import THEN 'storage_job_id' END,
                    CASE WHEN detach_marker THEN 'media_cleanup_round_id' END],NULL))
                  || CASE WHEN detach_owner OR detach_import OR NOT target.details ? 'media_capture_history'
                          THEN jsonb_build_object('media_capture_history',jsonb_strip_nulls(jsonb_build_object(
                              'format',1,'state','round_deleted','round_id',$3::text,
                              'owner_id',CASE WHEN detach_owner AND $6::text IS NOT NULL THEN $5::text END,
                              'owner_kind',CASE WHEN detach_owner THEN $6::text END,
                              'import_job_id',CASE WHEN detach_import THEN $7::text END)))
                          ELSE '{}'::jsonb END
            FROM target WHERE a.project_id=$1 AND a.id=target.id
                AND (detach_owner OR detach_import OR detach_marker OR NOT target.details ? 'media_capture_history')
         ) SELECT EXISTS(SELECT FROM target)",
    ).bind(project).bind(&attachment.id).bind(round).bind(task).bind(&attachment.owner_id)
        .bind(&attachment.owner_kind).bind(&attachment.import_id).fetch_one(db).await?;
    if !found {
        return Err(changed("attachment", &attachment.id));
    }
    Ok(())
}

async fn remove_attachment(
    db: &mut PgConnection,
    project: &str,
    attachment: &Attachment,
) -> Result<u64, Fault> {
    sqlx::query("DELETE FROM checklist.object_references WHERE project_id=$1 AND ref_kind='attachment' AND ref_id=$2")
        .bind(project).bind(&attachment.id).execute(&mut *db).await?;
    Ok(sqlx::query(
        "DELETE FROM checklist.attachments a WHERE project_id=$1 AND id=$2 AND task_id IS NULL
        AND sha256(convert_to(to_jsonb(a)::text,'UTF8'))=$3",
    )
    .bind(project)
    .bind(&attachment.id)
    .bind(&attachment.witness)
    .execute(db)
    .await?
    .rows_affected())
}

pub(super) async fn apply_records(
    db: &mut PgConnection,
    project: &str,
    rows: &[Record],
) -> Result<(), Fault> {
    for row in rows {
        match row.family {
            Family::Hold => {
                let result = sqlx::query(
                    "DELETE FROM checklist.storage_holds h WHERE project_id=$1 AND id=$2
                    AND kind='media_reference' AND sha256(convert_to(to_jsonb(h)::text,'UTF8'))=$3",
                )
                .bind(project)
                .bind(&row.id)
                .bind(&row.witness)
                .execute(&mut *db)
                .await?;
                if result.rows_affected() != 1 {
                    return Err(changed(row.record_type(), &row.id));
                }
            }
            Family::Import if row.paired_attachment.is_some() => {
                let absent: bool = sqlx::query_scalar(
                    "SELECT NOT EXISTS(SELECT FROM checklist.storage_jobs WHERE project_id=$1 AND id=$2)",
                ).bind(project).bind(&row.id).fetch_one(&mut *db).await?;
                if !absent {
                    return Err(changed(row.record_type(), &row.id));
                }
            }
            Family::Import => {
                erase_job(db, project, &row.id, &row.witness, "attachment_import").await?
            }
            Family::Owner => {
                erase_job(db, project, &row.id, &row.witness, "media_attachment_owner").await?
            }
        }
    }
    Ok(())
}

async fn erase_job(
    db: &mut PgConnection,
    project: &str,
    id: &str,
    witness: &[u8],
    kind: &str,
) -> Result<(), Fault> {
    sqlx::query(
        "DELETE FROM checklist.object_references WHERE project_id=$1 AND ref_id=$2
        AND ref_kind IN ('attachment_import','storage_job')",
    )
    .bind(project)
    .bind(id)
    .execute(&mut *db)
    .await?;
    let changed_rows = sqlx::query(
        "DELETE FROM checklist.storage_jobs j WHERE project_id=$1 AND id=$2 AND kind=$3
        AND sha256(convert_to(to_jsonb(j)::text,'UTF8'))=$4",
    )
    .bind(project)
    .bind(id)
    .bind(kind)
    .bind(witness)
    .execute(db)
    .await?;
    if changed_rows.rows_affected() != 1 {
        return Err(changed("storage_job", id));
    }
    Ok(())
}

fn changed(family: &str, id: &str) -> Fault {
    Fault::Rule(
        "MEDIA_CONTEXT_CHANGED",
        json!({
            "check":"capture_record","record_type":family,"record_id":id
        }),
    )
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
    let owner_ids = owners.into_iter().map(|(id, _)| id).collect();
    Ok(owner_ids)
}
