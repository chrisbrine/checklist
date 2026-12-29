//! Managed S3+PG attachment stager and snapshot store adapters backed by an
//! injected `ManagedObjectBackend` (`CL-747`, `CL-750`, `CL-997`).

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use checklist_integration_activity::{
    ActivityError, PgDetailsSnapshotStore, SNAPSHOT_FILENAME, SnapshotAttachmentStore,
    SnapshotFuture, SnapshotObjectWrite, SnapshotWriteRequest, StoredSnapshotAttachment,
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
const MAX_SEGMENT_RAW_BYTES: usize = 120;
const MAX_SEGMENT_ESCAPED_BYTES: usize = 200;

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

struct StagedAttachmentSpec {
    attachment_id: String,
    filename: String,
    media_type: String,
    is_snapshot: bool,
}

impl BackendAttachmentStager {
    async fn put_managed_attachment(
        &self,
        project_id: &str,
        spec: StagedAttachmentSpec,
        bytes: Vec<u8>,
    ) -> Result<StagedAttachment, IntakeError> {
        let sha256 = sha256_array(&bytes);
        let size = bytes.len() as u64;
        let bucket = self.backend.managed_bucket().to_owned();
        let object_id = Uuid::new_v4();
        let key = integration_object_key(
            project_id,
            &spec.attachment_id,
            1,
            object_id,
            &spec.filename,
        );
        self.backend
            .put_managed_final(&bucket, &key, sha256, bytes)
            .await
            .map_err(|e| IntakeError::invalid(format!("managed object put failed: {e}")))?;
        Ok(StagedAttachment {
            attachment_id: spec.attachment_id,
            is_snapshot: spec.is_snapshot,
            filename: spec.filename,
            media_type: spec.media_type,
            size,
            sha256,
            object_ref: Some(StagedObjectRef {
                object_id,
                series_id: Uuid::new_v4(),
                bucket,
                object_key: key,
            }),
            inline_snapshot_summary: None,
        })
    }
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
                target: ManagedAttachmentTarget::BridgeResponse,
            })
        })
    }

    fn stage_downloaded_bytes<'a>(
        &'a self,
        project_id: &'a str,
        attachment_id: &'a str,
        filename: &'a str,
        media_type: &'a str,
        bytes: Vec<u8>,
    ) -> IntakeFuture<'a, Result<StagedAttachment, IntakeError>> {
        let spec = StagedAttachmentSpec {
            attachment_id: attachment_id.to_owned(),
            filename: filename.to_owned(),
            media_type: media_type.to_owned(),
            is_snapshot: false,
        };
        Box::pin(async move { self.put_managed_attachment(project_id, spec, bytes).await })
    }

    fn stage_generated_bytes<'a>(
        &'a self,
        project_id: &'a str,
        filename: &'a str,
        media_type: &'a str,
        bytes: Vec<u8>,
    ) -> IntakeFuture<'a, Result<StagedAttachment, IntakeError>> {
        let spec = StagedAttachmentSpec {
            attachment_id: Uuid::new_v4().to_string(),
            is_snapshot: filename == SNAPSHOT_FILENAME,
            filename: filename.to_owned(),
            media_type: media_type.to_owned(),
        };
        Box::pin(async move { self.put_managed_attachment(project_id, spec, bytes).await })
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
        if let Some(loc) = self
            .pg
            .load_object_locator(project_id, task_id, attachment_id)
            .await?
            && loc.size > 0
            && loc.size <= S3_FALLBACK_READ_MAX_BYTES as u64
            && let Some(bytes) = self
                .backend
                .read_managed_bytes(
                    &loc.bucket,
                    &loc.object_key,
                    loc.size,
                    S3_FALLBACK_READ_MAX_BYTES,
                )
                .await
                .map_err(|e| ActivityError::Snapshot(format!("read snapshot object: {e}")))?
        {
            return Ok(Some(bytes));
        }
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
        let size = self
            .pg
            .load_attachment_size(project_id, task_id, attachment_id)
            .await?
            .unwrap_or(S3_FALLBACK_READ_MAX_BYTES as u64);
        self.backend
            .read_managed_bytes(bucket, &key, size, S3_FALLBACK_READ_MAX_BYTES)
            .await
            .map_err(|e| ActivityError::Snapshot(format!("read snapshot object: {e}")))
    }

    async fn save_inner(
        &self,
        request: SnapshotWriteRequest,
    ) -> Result<StoredSnapshotAttachment, ActivityError> {
        let target = self
            .pg
            .prepare_object_target(
                &request.project_id,
                &request.task_id,
                request.existing_attachment_id.as_deref(),
            )
            .await?;
        let bucket = self.backend.managed_bucket().to_owned();
        let object_id = Uuid::new_v4();
        let key = integration_object_key(
            &request.project_id,
            &target.attachment_id,
            target.object_version,
            object_id,
            &request.filename,
        );
        // Embed `object_id` so every upload uses a unique immutable S3 key before PG commit.
        self.backend
            .put_managed_final(&bucket, &key, request.sha256, request.bytes.clone())
            .await
            .map_err(|e| ActivityError::Snapshot(format!("store snapshot object: {e}")))?;
        self.pg
            .save_with_object(
                request,
                SnapshotObjectWrite {
                    attachment_id: target.attachment_id,
                    object_id,
                    series_id: target.series_id,
                    object_version: target.object_version,
                    bucket,
                    object_key: key,
                },
            )
            .await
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

fn integration_object_key(
    project_id: &str,
    attachment_id: &str,
    object_version: i64,
    object_id: Uuid,
    filename: &str,
) -> String {
    format!(
        "projects/{project_id}/shared/integration/{attachment_id}/v{object_version}/{object_id}-{}",
        safe_segment(filename)
    )
}

fn sha256_array(bytes: &[u8]) -> [u8; 32] {
    digest::digest(&digest::SHA256, bytes)
        .as_ref()
        .try_into()
        .expect("sha256 is 32 bytes")
}

fn safe_segment(name: &str) -> String {
    let (mut cleaned, mut escaped) = (String::new(), 0usize);
    for ch in name
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '/' | '\\' | '%'))
    {
        let mut buf = [0u8; 4];
        let esc_len: usize = ch
            .encode_utf8(&mut buf)
            .bytes()
            .map(|b| 3 - 2 * usize::from(b.is_ascii_alphanumeric() || b"-_.~".contains(&b)))
            .sum();
        if cleaned.len() + ch.len_utf8() > MAX_SEGMENT_RAW_BYTES
            || escaped + esc_len > MAX_SEGMENT_ESCAPED_BYTES
        {
            break;
        }
        cleaned.push(ch);
        escaped += esc_len;
    }
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        SNAPSHOT_FILENAME.to_owned()
    } else {
        cleaned
    }
}
