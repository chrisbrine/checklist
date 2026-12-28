//! Snapshot serialization, parsing, content digesting and storage abstractions
//! for `external-snapshot.json` (`docs/external-integrations.md` §4.3, §6.3).

mod parse;
mod pg_store;

use std::future::Future;
use std::pin::Pin;

use checklist_integration_core::{
    ExternalItem, IntegrationReasonCode, SNAPSHOT_MAX_BYTES, truncate_utf8_bytes,
};
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};

use crate::error::ActivityError;

pub use parse::parse_prior_snapshot;
pub use pg_store::{
    PgDetailsSnapshotStore, PreparedSnapshotTarget, SnapshotObjectLocator, SnapshotObjectWrite,
};

/// Canonical filename for the full external snapshot attachment (§4.3, §6.3).
pub const SNAPSHOT_FILENAME: &str = "external-snapshot.json";

/// Boxed future returned by `SnapshotAttachmentStore` operations.
pub type SnapshotFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Non-fatal skipped attachment entry retained in `external-snapshot.json` (§4.3).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SkippedSnapshotAttachment {
    pub filename: String,
    pub reason_code: IntegrationReasonCode,
}

/// Versioned JSON document stored in `external-snapshot.json` (§4.3, §6.3).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExternalSnapshotDocument {
    pub schema_version: u32,
    pub item: ExternalItem,
    #[serde(default)]
    pub skipped_attachments: Vec<SkippedSnapshotAttachment>,
    #[serde(default)]
    truncated_raw_payloads: bool,
}

/// Request passed to `SnapshotAttachmentStore::save_snapshot` outside any DB transaction.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SnapshotWriteRequest {
    pub project_id: String,
    pub task_id: String,
    pub provider_id: String,
    pub external_item_id: String,
    pub external_key: String,
    pub filename: String,
    pub bytes: Vec<u8>,
    pub sha256: [u8; 32],
    pub existing_attachment_id: Option<String>,
}

/// Receipt returned after staging/storing a refreshed `external-snapshot.json` attachment.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoredSnapshotAttachment {
    pub attachment_id: String,
    pub filename: String,
    pub bytes: usize,
    pub sha256: [u8; 32],
}

/// Async storage abstraction for reading prior snapshots and refreshing
/// `external-snapshot.json` when external state changes or exceeds 16 KiB (§6.3).
pub trait SnapshotAttachmentStore: Send + Sync {
    /// True only for `NoopSnapshotStore`, which cannot persist snapshots.
    fn is_noop(&self) -> bool {
        false
    }

    fn load_snapshot<'a>(
        &'a self,
        project_id: &'a str,
        task_id: &'a str,
        attachment_id: &'a str,
    ) -> SnapshotFuture<'a, Result<Option<Vec<u8>>, ActivityError>>;

    fn save_snapshot<'a>(
        &'a self,
        request: SnapshotWriteRequest,
    ) -> SnapshotFuture<'a, Result<StoredSnapshotAttachment, ActivityError>>;
}

/// Default no-op snapshot store used when callers do not attach a snapshot store.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopSnapshotStore;

impl SnapshotAttachmentStore for NoopSnapshotStore {
    fn is_noop(&self) -> bool {
        true
    }

    fn load_snapshot<'a>(
        &'a self,
        _project_id: &'a str,
        _task_id: &'a str,
        _attachment_id: &'a str,
    ) -> SnapshotFuture<'a, Result<Option<Vec<u8>>, ActivityError>> {
        Box::pin(async { Ok(None) })
    }

    fn save_snapshot<'a>(
        &'a self,
        _request: SnapshotWriteRequest,
    ) -> SnapshotFuture<'a, Result<StoredSnapshotAttachment, ActivityError>> {
        Box::pin(async {
            Err(ActivityError::Snapshot(
                "snapshot attachment store is not configured".to_owned(),
            ))
        })
    }
}

/// Compute a deterministic 32-byte SHA-256 digest over a fetched `ExternalItem`.
pub fn compute_content_sha256(item: &ExternalItem) -> Result<[u8; 32], ActivityError> {
    let bytes = serde_json::to_vec(item)
        .map_err(|err| ActivityError::Serialization(format!("serialize external item: {err}")))?;
    Ok(sha256_bytes(&bytes))
}

/// Serialize `item` into an `external-snapshot.json` byte buffer bounded to 16 MiB (§4.3).
pub fn serialize_snapshot_bounded(
    item: &ExternalItem,
) -> Result<(Vec<u8>, [u8; 32]), ActivityError> {
    let mut doc = ExternalSnapshotDocument {
        schema_version: 1,
        item: item.clone(),
        skipped_attachments: Vec::new(),
        truncated_raw_payloads: false,
    };
    let max_bytes = SNAPSHOT_MAX_BYTES as usize;
    let bytes = encode_doc(&doc)?;
    if bytes.len() <= max_bytes {
        let hash = sha256_bytes(&bytes);
        return Ok((bytes, hash));
    }
    doc.item.raw_payloads.clear();
    doc.truncated_raw_payloads = true;
    let bytes = encode_doc(&doc)?;
    if bytes.len() <= max_bytes {
        let hash = sha256_bytes(&bytes);
        return Ok((bytes, hash));
    }
    trim_oversized_item(&mut doc.item);
    let bytes = encode_doc(&doc)?;
    if bytes.len() > max_bytes {
        return Err(ActivityError::Snapshot(
            "external-snapshot.json exceeds 16 MiB cap even after trimming".to_owned(),
        ));
    }
    let hash = sha256_bytes(&bytes);
    Ok((bytes, hash))
}

fn encode_doc(doc: &ExternalSnapshotDocument) -> Result<Vec<u8>, ActivityError> {
    serde_json::to_vec(doc)
        .map_err(|err| ActivityError::Serialization(format!("serialize snapshot: {err}")))
}

fn trim_oversized_item(item: &mut ExternalItem) {
    const MAX_BODY: usize = 512 * 1024;
    const MAX_COMMENT: usize = 64 * 1024;
    if item.body_markdown.len() > MAX_BODY {
        item.body_markdown = truncate_utf8_bytes(&item.body_markdown, MAX_BODY).to_owned();
    }
    for comment in &mut item.comments {
        if comment.body_markdown.len() > MAX_COMMENT {
            comment.body_markdown =
                truncate_utf8_bytes(&comment.body_markdown, MAX_COMMENT).to_owned();
        }
    }
}

fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    let d = digest(&SHA256, bytes);
    let mut out = [0u8; 32];
    out.copy_from_slice(d.as_ref());
    out
}
