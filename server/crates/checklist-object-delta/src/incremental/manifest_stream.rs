use super::{
    SnapshotManifestObject, SnapshotManifestWriter,
    reconcile::{ManifestLiveRow, manifest_live_page},
};
use crate::{Res, unproved};
use checklist_object_operations::{
    backend::Locator,
    backups::{FileProof, StoredObject},
};
use sqlx::PgConnection;
use tokio::io::AsyncWrite;
use uuid::Uuid;

const MANIFEST_PAGE: i64 = 2048;

pub async fn stream_manifest_pages(
    db: &mut PgConnection,
    id: &str,
    parent_proof_order: Option<i64>,
    bucket: &str,
    manifest: &mut SnapshotManifestWriter<impl AsyncWrite + Unpin>,
) -> Res<i64> {
    let (mut observed, mut after) = (0i64, None);
    loop {
        let page = manifest_live_page(db, id, parent_proof_order, after, MANIFEST_PAGE).await?;
        if page.is_empty() {
            return Ok(observed);
        }
        observed += write_manifest_page(page, bucket, manifest, &mut after).await?;
    }
}

async fn write_manifest_page(
    page: Vec<ManifestLiveRow>,
    bucket: &str,
    manifest: &mut SnapshotManifestWriter<impl AsyncWrite + Unpin>,
    after: &mut Option<Uuid>,
) -> Res<i64> {
    let mut written = 0i64;
    for row in page {
        *after = Some(row.object_id);
        manifest
            .write_line(&live_row_to_manifest(row, bucket)?)
            .await?;
        written += 1;
    }
    Ok(written)
}

fn live_row_to_manifest(row: ManifestLiveRow, bucket: &str) -> Res<SnapshotManifestObject> {
    let proof = FileProof {
        bytes: row.size.try_into().map_err(unproved)?,
        sha256: row.sha256.as_slice().try_into().map_err(unproved)?,
    };
    let backup = StoredObject {
        locator: Locator::new(bucket, &row.locator)?,
        proof,
    };
    Ok(SnapshotManifestObject {
        id: row.object_id,
        source: row.source_locator.0,
        backup,
    })
}
