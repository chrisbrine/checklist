//! Managed S3+PG attachment stager and snapshot store adapters backed by an
//! injected `ManagedObjectBackend` (`CL-747`, `CL-750`).

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use checklist_integration_activity::{
    ActivityError, PgDetailsSnapshotStore, SNAPSHOT_FILENAME, SnapshotAttachmentStore,
    SnapshotFuture, SnapshotWriteRequest, StoredSnapshotAttachment,
};
use checklist_integration_edge::ManagedAttachmentTarget;
use checklist_integration_intake::{
    AttachmentStager, IntakeError, IntakeFuture, PreparedDownloadTarget, StagedAttachment,
    StagedObjectRef,
};
use checklist_store_core::Primary;
use ring::digest;
use uuid::Uuid;

const S3_FALLBACK_READ_MAX_BYTES: usize = 8 * 1024 * 1024;

/// Boxed `Send` future returned by `ManagedObjectBackend`.
pub type ObjectBackendFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Narrow managed-object storage contract implemented by `checklist-server`
/// over `checklist_object_operations::backend::Maintenance`.
pub trait ManagedObjectBackend: Send + Sync {
    fn managed_bucket(&self) -> &str;

    fn put_managed_final<'a>(
        &'a self,
        bucket: &'a str,
        key: &'a str,
        sha256: [u8; 32],
        bytes: Vec<u8>,
    ) -> ObjectBackendFuture<'a, Result<(), String>>;

    fn read_managed_bytes<'a>(
        &'a self,
        bucket: &'a str,
        key: &'a str,
        size: u64,
        limit: usize,
    ) -> ObjectBackendFuture<'a, Result<Option<Vec<u8>>, String>>;
}

/// Build production `AttachmentStager` and `SnapshotAttachmentStore` backed by
/// Garage S3 (`backend`) and PostgreSQL (`PgDetailsSnapshotStore`).
pub fn build_managed_stores(
    primary: Arc<Primary>,
    backend: Arc<dyn ManagedObjectBackend>,
) -> (Arc<dyn AttachmentStager>, Arc<dyn SnapshotAttachmentStore>) {
    let stager = Arc::new(BackendAttachmentStager {
        backend: Arc::clone(&backend),
    });
    let snapshots = Arc::new(BackendSnapshotStore {
        backend,
        pg: PgDetailsSnapshotStore::new(primary),
    });
    (stager, snapshots)
}

struct BackendAttachmentStager {
    backend: Arc<dyn ManagedObjectBackend>,
}

impl AttachmentStager for BackendAttachmentStager {
    fn prepare_download_target<'a>(
        &'a self,
        _project_id: &'a str,
        _filename: &'a str,
        _declared_bytes: Option<u64>,
    ) -> IntakeFuture<'a, Result<PreparedDownloadTarget, IntakeError>> {
        Box::pin(async move {
            Ok(PreparedDownloadTarget {
                attachment_id: Uuid::new_v4().to_string(),
                target: ManagedAttachmentTarget::BoundedDigestOnly,
            })
        })
    }

    fn stage_generated_bytes<'a>(
        &'a self,
        project_id: &'a str,
        filename: &'a str,
        media_type: &'a str,
        bytes: Vec<u8>,
    ) -> IntakeFuture<'a, Result<StagedAttachment, IntakeError>> {
        let project_id = project_id.to_owned();
        let filename = filename.to_owned();
        let media_type = media_type.to_owned();
        Box::pin(async move {
            let attachment_id = Uuid::new_v4().to_string();
            let sha256 = sha256_array(&bytes);
            let size = bytes.len() as u64;
            let bucket = self.backend.managed_bucket().to_owned();
            let key = format!(
                "projects/{project_id}/shared/integration/{attachment_id}/v1/{}",
                safe_segment(&filename)
            );
            self.backend
                .put_managed_final(&bucket, &key, sha256, bytes)
                .await
                .map_err(|e| IntakeError::invalid(format!("managed object put failed: {e}")))?;
            Ok(StagedAttachment {
                attachment_id,
                is_snapshot: filename == SNAPSHOT_FILENAME,
                filename,
                media_type,
                size,
                sha256,
                object_ref: Some(StagedObjectRef {
                    object_id: Uuid::new_v4(),
                    series_id: Uuid::new_v4(),
                    bucket,
                    object_key: key,
                }),
                inline_snapshot_summary: None,
            })
        })
    }
}

struct BackendSnapshotStore {
    backend: Arc<dyn ManagedObjectBackend>,
    pg: PgDetailsSnapshotStore,
}

impl BackendSnapshotStore {
    async fn load_inner(
        &self,
        project_id: &str,
        task_id: &str,
        attachment_id: &str,
    ) -> Result<Option<Vec<u8>>, ActivityError> {
        if let Some(inline) = self
            .pg
            .load_snapshot(project_id, task_id, attachment_id)
            .await?
        {
            return Ok(Some(inline));
        }
        let bucket = self.backend.managed_bucket();
        let key = format!(
            "projects/{project_id}/shared/integration/{attachment_id}/v1/{SNAPSHOT_FILENAME}"
        );
        self.backend
            .read_managed_bytes(
                bucket,
                &key,
                S3_FALLBACK_READ_MAX_BYTES as u64,
                S3_FALLBACK_READ_MAX_BYTES,
            )
            .await
            .map_err(|e| ActivityError::Snapshot(format!("read snapshot object: {e}")))
    }

    async fn save_inner(
        &self,
        request: SnapshotWriteRequest,
    ) -> Result<StoredSnapshotAttachment, ActivityError> {
        let project_id = request.project_id.clone();
        let task_id = request.task_id.clone();
        let sha256 = request.sha256;
        let bytes = request.bytes.clone();
        let stored = self.pg.save_snapshot(request).await?;
        let bucket = self.backend.managed_bucket();
        let key = format!(
            "projects/{project_id}/tickets/{task_id}/integration/{}/v1/{}",
            stored.attachment_id,
            safe_segment(&stored.filename)
        );
        self.backend
            .put_managed_final(bucket, &key, sha256, bytes)
            .await
            .map_err(|e| ActivityError::Snapshot(format!("store snapshot object: {e}")))?;
        Ok(stored)
    }
}

impl SnapshotAttachmentStore for BackendSnapshotStore {
    fn load_snapshot<'a>(
        &'a self,
        project_id: &'a str,
        task_id: &'a str,
        attachment_id: &'a str,
    ) -> SnapshotFuture<'a, Result<Option<Vec<u8>>, ActivityError>> {
        Box::pin(self.load_inner(project_id, task_id, attachment_id))
    }

    fn save_snapshot<'a>(
        &'a self,
        request: SnapshotWriteRequest,
    ) -> SnapshotFuture<'a, Result<StoredSnapshotAttachment, ActivityError>> {
        Box::pin(self.save_inner(request))
    }
}

fn sha256_array(bytes: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    out.copy_from_slice(digest::digest(&digest::SHA256, bytes).as_ref());
    out
}

fn safe_segment(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '/' | '\\' | '%'))
        .take(120)
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        SNAPSHOT_FILENAME.to_owned()
    } else {
        cleaned
    }
}
