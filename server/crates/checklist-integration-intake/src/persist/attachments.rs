//! Managed attachment, backing `checklist.objects` and `checklist.object_references` persistence
//! inside the atomic intake transaction (`CL-748`, `f-3`).

use serde_json::{Map, Value, json};
use sqlx::PgConnection;

use crate::error::IntakeError;
use crate::types::{StagedAttachment, StagedObjectRef};

const INSERT_STAGED_ATTACHMENT_SQL: &str = "INSERT INTO checklist.attachments (
                 project_id, id, revision, task_id, artifact_id, name,
                 mode, availability, sha256, size, created_at, details
             ) VALUES (
                 $1, $2, 1, $3, $2, $4, 'managed', 'available', $5, $6, clock_timestamp(), $7
             )";

const INSERT_STAGED_OBJECT_SQL: &str = "INSERT INTO checklist.objects (
                 id, object_series_id, project_id, ticket_id, kind, revision,
                 object_version, bucket, bucket_role, object_key, display_name,
                 size, sha256, state, created_at, updated_at
             ) VALUES (
                 $1, $2, $3, $4, 'attachment', 1,
                 1, $5, 'managed', $6, $7,
                 $8, $9, 'available', clock_timestamp(), clock_timestamp()
             )";

const INSERT_STAGED_OBJECT_REF_SQL: &str = "INSERT INTO checklist.object_references (
                 object_id, ref_kind, ref_id, representation, project_id, ticket_id, active
             ) VALUES (
                 $1, 'attachment', $2, 'original', $3, $4, true
             )";

pub(super) async fn persist_staged_attachments(
    db: &mut PgConnection,
    project_id: &str,
    task_id: &str,
    provider_id: &str,
    staged: &[StagedAttachment],
) -> Result<usize, IntakeError> {
    let author = format!("service:integration-{provider_id}");
    for file in staged {
        insert_one_staged_attachment(db, (project_id, task_id, &author), file).await?;
    }
    Ok(staged.len())
}

async fn insert_one_staged_attachment(
    db: &mut PgConnection,
    owner: (&str, &str, &str),
    file: &StagedAttachment,
) -> Result<(), IntakeError> {
    let (project_id, task_id, author) = owner;
    let byte_len = i64::try_from(file.size)
        .map_err(|_| IntakeError::invalid("staged attachment size exceeds i64"))?;
    let mut meta = Map::new();
    meta.insert("is_external_snapshot".into(), json!(file.is_snapshot));
    meta.insert("content_type".into(), json!(file.media_type));
    meta.insert("origin".into(), json!("integration_import"));
    meta.insert("author".into(), json!(author));
    if let Some(summary) = &file.inline_snapshot_summary {
        meta.insert("inline_snapshot_summary".into(), summary.clone());
    }
    sqlx::query(INSERT_STAGED_ATTACHMENT_SQL)
        .bind(project_id)
        .bind(&file.attachment_id)
        .bind(task_id)
        .bind(&file.filename)
        .bind(file.sha256.as_slice())
        .bind(byte_len)
        .bind(Value::Object(meta))
        .execute(&mut *db)
        .await?;
    if let Some(obj) = &file.object_ref {
        insert_backing_object(db, project_id, task_id, file, obj, byte_len).await?;
    }
    Ok(())
}

async fn insert_backing_object(
    db: &mut PgConnection,
    project_id: &str,
    task_id: &str,
    file: &StagedAttachment,
    obj: &StagedObjectRef,
    byte_len: i64,
) -> Result<(), IntakeError> {
    sqlx::query(INSERT_STAGED_OBJECT_SQL)
        .bind(obj.object_id)
        .bind(obj.series_id)
        .bind(project_id)
        .bind(task_id)
        .bind(&obj.bucket)
        .bind(&obj.object_key)
        .bind(&file.filename)
        .bind(byte_len)
        .bind(file.sha256.as_slice())
        .execute(&mut *db)
        .await?;
    sqlx::query(INSERT_STAGED_OBJECT_REF_SQL)
        .bind(obj.object_id)
        .bind(&file.attachment_id)
        .bind(project_id)
        .bind(task_id)
        .execute(db)
        .await?;
    Ok(())
}
