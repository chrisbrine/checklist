//! Managed-object and PG inline-summary `SnapshotReader` for `external_item_get` (`CL-755`).

use std::sync::Arc;

use checklist_store_core::{Lane, Primary};
use serde_json::Value;

use crate::error::IntakeError;
use crate::external_items::types::{EXTERNAL_ITEM_GET_MAX_BYTES, SnapshotReader};
use crate::fetcher::IntakeFuture;

const SNAPSHOT_OBJECT_LOCATOR_SQL: &str = "SELECT o.bucket, o.object_key, o.size::bigint
     FROM checklist.object_references r
     JOIN checklist.objects o ON o.id = r.object_id
     WHERE r.project_id = $1
       AND r.ref_kind = 'attachment'
       AND r.ref_id = $2
       AND r.active = true
       AND r.representation = 'original'
       AND o.state = 'available'
     LIMIT 1";

const INLINE_SNAPSHOT_SUMMARY_SQL: &str = "SELECT details->'inline_snapshot_summary'
     FROM checklist.attachments
     WHERE project_id = $1 AND id = $2 AND unlinked = false";

/// Bounded managed-object byte prefix reader abstraction (backed by Garage `Maintenance::read_prefix`
/// in production or an in-memory stub in tests).
pub trait ObjectPrefixReader: Send + Sync {
    /// Read at most `limit` bytes from the managed object at `(bucket, object_key)` with total `size`.
    fn read_prefix<'a>(
        &'a self,
        bucket: &'a str,
        object_key: &'a str,
        size: u64,
        limit: usize,
    ) -> IntakeFuture<'a, Result<Option<Vec<u8>>, IntakeError>>;
}

/// Production `SnapshotReader` that reads bounded `external-snapshot.json` bytes from managed
/// object storage when an `ObjectPrefixReader` and active `checklist.objects` reference exist,
/// falling back gracefully to `checklist.attachments.details["inline_snapshot_summary"]`
/// in PG-only environments or tests without Garage.
#[derive(Clone)]
pub struct PgObjectSnapshotReader {
    primary: Arc<Primary>,
    object_reader: Option<Arc<dyn ObjectPrefixReader>>,
}

impl PgObjectSnapshotReader {
    /// Construct a snapshot reader over `primary` and an optional managed-object prefix reader.
    pub fn new(primary: Arc<Primary>, object_reader: Option<Arc<dyn ObjectPrefixReader>>) -> Self {
        Self {
            primary,
            object_reader,
        }
    }

    async fn read_impl(
        &self,
        project_id: &str,
        attachment_id: &str,
    ) -> Result<Option<Vec<u8>>, IntakeError> {
        if let Some(reader) = &self.object_reader
            && let Some((bucket, key, size)) =
                lookup_object_locator(&self.primary, project_id, attachment_id).await?
            && let Ok(byte_len) = u64::try_from(size)
            && byte_len > 0
            && let Some(bytes) = reader
                .read_prefix(&bucket, &key, byte_len, EXTERNAL_ITEM_GET_MAX_BYTES)
                .await?
        {
            return Ok(Some(bytes));
        }
        lookup_inline_summary(&self.primary, project_id, attachment_id).await
    }
}

impl SnapshotReader for PgObjectSnapshotReader {
    fn read_snapshot<'a>(
        &'a self,
        project_id: &'a str,
        attachment_id: &'a str,
    ) -> IntakeFuture<'a, Result<Option<Vec<u8>>, IntakeError>> {
        Box::pin(self.read_impl(project_id, attachment_id))
    }
}

async fn lookup_object_locator(
    primary: &Primary,
    project_id: &str,
    attachment_id: &str,
) -> Result<Option<(String, String, i64)>, IntakeError> {
    let (mut tx, _) = primary.begin(Lane::Read).await?;
    let row: Option<(String, String, i64)> = sqlx::query_as(SNAPSHOT_OBJECT_LOCATOR_SQL)
        .bind(project_id)
        .bind(attachment_id)
        .fetch_optional(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(row)
}

async fn lookup_inline_summary(
    primary: &Primary,
    project_id: &str,
    attachment_id: &str,
) -> Result<Option<Vec<u8>>, IntakeError> {
    let (mut tx, _) = primary.begin(Lane::Read).await?;
    let summary: Option<Option<Value>> = sqlx::query_scalar(INLINE_SNAPSHOT_SUMMARY_SQL)
        .bind(project_id)
        .bind(attachment_id)
        .fetch_optional(&mut *tx)
        .await?;
    tx.commit().await?;
    let Some(Some(val)) = summary else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let bytes = serde_json::to_vec(&val)
        .map_err(|err| IntakeError::invalid(format!("inline snapshot encode failed: {err}")))?;
    Ok(Some(bytes))
}
