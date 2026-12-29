//! Managed S3 object locator and metadata coordination for `PgDetailsSnapshotStore` (`CL-997`).

use checklist_store_core::Lane;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::ActivityError;
use crate::snapshot::{SnapshotWriteRequest, StoredSnapshotAttachment};

use super::{PgDetailsSnapshotStore, prepare_attachment_fields, upsert_attachment_in_tx};

const LOAD_ATTACHMENT_SIZE_SQL: &str = "SELECT size::bigint
     FROM checklist.attachments
     WHERE project_id = $1 AND id = $2 AND task_id = $3 AND unlinked = false";

const LOAD_ATTACHMENT_REV_SQL: &str = "SELECT revision::bigint
     FROM checklist.attachments
     WHERE project_id = $1 AND id = $2 AND task_id = $3";

const LOAD_OBJECT_LOCATOR_SQL: &str = "SELECT o.bucket, o.object_key, o.size::bigint
     FROM checklist.object_references r
     JOIN checklist.objects o ON o.id = r.object_id
     JOIN checklist.attachments a
       ON a.project_id = r.project_id AND a.id = r.ref_id AND a.task_id = r.ticket_id
     WHERE r.project_id = $1
       AND r.ticket_id = $2
       AND r.ref_kind = 'attachment'
       AND r.ref_id = $3
       AND r.active = true
       AND r.representation = 'original'
       AND o.state = 'available'
       AND a.unlinked = false
     LIMIT 1";

const LOAD_OBJECT_SERIES_SQL: &str = "SELECT o.object_series_id, MAX(o.object_version)::bigint
     FROM checklist.object_references r
     JOIN checklist.objects o ON o.id = r.object_id
     WHERE r.project_id = $1
       AND r.ref_kind = 'attachment'
       AND r.ref_id = $2
       AND r.representation = 'original'
     GROUP BY o.object_series_id
     ORDER BY MAX(o.object_version) DESC
     LIMIT 1";

const INSERT_SNAPSHOT_OBJECT_SQL: &str = "INSERT INTO checklist.objects (
         id, object_series_id, project_id, ticket_id, kind, revision,
         object_version, bucket, bucket_role, object_key, display_name,
         size, sha256, state, created_at, updated_at
     ) VALUES (
         $1, $2, $3, $4, 'attachment', 1,
         $5, $6, 'managed', $7, $8,
         $9, $10, 'available', clock_timestamp(), clock_timestamp()
     )";

const DEACTIVATE_SNAPSHOT_REFS_SQL: &str = "UPDATE checklist.object_references
     SET active = false
     WHERE project_id = $1
       AND ref_kind = 'attachment'
       AND ref_id = $2
       AND active = true
       AND representation = 'original'";

const INSERT_SNAPSHOT_REF_SQL: &str = "INSERT INTO checklist.object_references (
         object_id, ref_kind, ref_id, representation, project_id, ticket_id, active
     ) VALUES (
         $1, 'attachment', $2, 'original', $3, $4, true
     )";

/// Active managed S3 object locator for a persisted snapshot attachment.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SnapshotObjectLocator {
    pub bucket: String,
    pub object_key: String,
    pub size: u64,
}

/// Target attachment ID and next immutable object version chosen before S3 PUT.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreparedSnapshotTarget {
    pub attachment_id: String,
    pub series_id: Uuid,
    pub object_version: i64,
}

/// Persisted managed S3 object metadata to record after S3 PUT succeeds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SnapshotObjectWrite {
    pub attachment_id: String,
    pub object_id: Uuid,
    pub series_id: Uuid,
    pub object_version: i64,
    pub bucket: String,
    pub object_key: String,
}

impl PgDetailsSnapshotStore {
    /// Look up the active managed S3 object locator for `attachment_id` on `task_id`.
    pub async fn load_object_locator(
        &self,
        project_id: &str,
        task_id: &str,
        attachment_id: &str,
    ) -> Result<Option<SnapshotObjectLocator>, ActivityError> {
        let (mut tx, _) = self.primary.begin(Lane::Read).await?;
        let row: Option<(String, String, i64)> = sqlx::query_as(LOAD_OBJECT_LOCATOR_SQL)
            .bind(project_id)
            .bind(task_id)
            .bind(attachment_id)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(row.and_then(|(bucket, object_key, size)| {
            u64::try_from(size).ok().map(|size| SnapshotObjectLocator {
                bucket,
                object_key,
                size,
            })
        }))
    }

    /// Look up the recorded byte size of a snapshot attachment row.
    pub async fn load_attachment_size(
        &self,
        project_id: &str,
        task_id: &str,
        attachment_id: &str,
    ) -> Result<Option<u64>, ActivityError> {
        let (mut tx, _) = self.primary.begin(Lane::Read).await?;
        let row: Option<Option<i64>> = sqlx::query_scalar(LOAD_ATTACHMENT_SIZE_SQL)
            .bind(project_id)
            .bind(attachment_id)
            .bind(task_id)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(row.flatten().and_then(|s| u64::try_from(s).ok()))
    }

    /// Choose the attachment ID and next immutable object version in a read-only
    /// transaction before uploading snapshot bytes to managed S3 storage.
    pub async fn prepare_object_target(
        &self,
        project_id: &str,
        task_id: &str,
        existing_attachment_id: Option<&str>,
    ) -> Result<PreparedSnapshotTarget, ActivityError> {
        let Some(existing_id) = existing_attachment_id else {
            return Ok(fresh_target());
        };
        let (mut tx, _) = self.primary.begin(Lane::Read).await?;
        let rev: Option<i64> = sqlx::query_scalar(LOAD_ATTACHMENT_REV_SQL)
            .bind(project_id)
            .bind(existing_id)
            .bind(task_id)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(revision) = rev else {
            tx.commit().await?;
            return Ok(fresh_target());
        };
        let series_row: Option<(Uuid, i64)> = sqlx::query_as(LOAD_OBJECT_SERIES_SQL)
            .bind(project_id)
            .bind(existing_id)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        let (series_id, next_version) = match series_row {
            Some((sid, max_ver)) => (sid, max_ver.max(revision).saturating_add(1)),
            None => (Uuid::new_v4(), revision.max(1).saturating_add(1)),
        };
        Ok(PreparedSnapshotTarget {
            attachment_id: existing_id.to_owned(),
            series_id,
            object_version: next_version,
        })
    }

    /// Commit an already-uploaded managed S3 snapshot object alongside its
    /// `checklist.attachments` upsert and active `checklist.object_references` swap.
    pub async fn save_with_object(
        &self,
        request: SnapshotWriteRequest,
        obj: SnapshotObjectWrite,
    ) -> Result<StoredSnapshotAttachment, ActivityError> {
        let (size, details) = prepare_attachment_fields(&request)?;
        let (mut tx, _) = self.primary.begin(Lane::Write).await?;
        let attachment_id =
            upsert_attachment_in_tx(&mut tx, &request, Some(&obj.attachment_id), size, details)
                .await?;
        insert_snapshot_object_in_tx(&mut tx, &request, &obj, &attachment_id, size).await?;
        tx.commit().await?;
        Ok(StoredSnapshotAttachment {
            attachment_id,
            filename: request.filename,
            bytes: request.bytes.len(),
            sha256: request.sha256,
        })
    }
}

fn fresh_target() -> PreparedSnapshotTarget {
    PreparedSnapshotTarget {
        attachment_id: Uuid::new_v4().to_string(),
        series_id: Uuid::new_v4(),
        object_version: 1,
    }
}

async fn insert_snapshot_object_in_tx(
    db: &mut PgConnection,
    request: &SnapshotWriteRequest,
    obj: &SnapshotObjectWrite,
    attachment_id: &str,
    size: i64,
) -> Result<(), ActivityError> {
    sqlx::query(INSERT_SNAPSHOT_OBJECT_SQL)
        .bind(obj.object_id)
        .bind(obj.series_id)
        .bind(&request.project_id)
        .bind(&request.task_id)
        .bind(obj.object_version)
        .bind(&obj.bucket)
        .bind(&obj.object_key)
        .bind(&request.filename)
        .bind(size)
        .bind(request.sha256.as_slice())
        .execute(&mut *db)
        .await?;
    sqlx::query(DEACTIVATE_SNAPSHOT_REFS_SQL)
        .bind(&request.project_id)
        .bind(attachment_id)
        .execute(&mut *db)
        .await?;
    sqlx::query(INSERT_SNAPSHOT_REF_SQL)
        .bind(obj.object_id)
        .bind(attachment_id)
        .bind(&request.project_id)
        .bind(&request.task_id)
        .execute(db)
        .await?;
    Ok(())
}
