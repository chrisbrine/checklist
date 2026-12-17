use super::{
    CaptureEffect, Captures, Error, FileProof, Res, StoredObject,
    manifest::{ManifestObject, ManifestWriter},
    unproved,
};
use checklist_object_delta::incremental::{
    CaptureMetadata, ManifestLiveRow, SealSummary, manifest_live_page, seal_incremental_objects,
};
use sqlx::PgConnection;
use tokio::io::AsyncWrite;
use uuid::Uuid;

const MANIFEST_PAGE: i64 = 2048;

impl Captures {
    pub(super) async fn seal_and_stream_manifest(
        &self,
        db: &mut PgConnection,
        operation: Uuid,
        metadata: &CaptureMetadata,
        manifest: &mut ManifestWriter<impl AsyncWrite + Unpin>,
        effect: &CaptureEffect,
    ) -> Res<SealSummary> {
        let summary = seal_incremental_objects(
            db,
            self.incarnation,
            &self.managed,
            &self.recovery,
            operation,
            effect.clone(),
        )
        .await?;
        let observed = stream_manifest_pages(
            db,
            &operation.to_string(),
            metadata.parent_proof_order,
            self.recovery.bucket(),
            manifest,
        )
        .await?;
        (observed == metadata.objects)
            .then_some(summary)
            .ok_or(Error::Unproved)
    }
}

async fn stream_manifest_pages(
    db: &mut PgConnection,
    id: &str,
    parent_proof_order: Option<i64>,
    bucket: &str,
    manifest: &mut ManifestWriter<impl AsyncWrite + Unpin>,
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
    manifest: &mut ManifestWriter<impl AsyncWrite + Unpin>,
    after: &mut Option<Uuid>,
) -> Res<i64> {
    let mut written = 0i64;
    for row in page {
        *after = Some(row.object_id);
        manifest.write_line(&live_row_to_manifest(row, bucket)?).await?;
        written += 1;
    }
    Ok(written)
}

fn live_row_to_manifest(row: ManifestLiveRow, bucket: &str) -> Res<ManifestObject> {
    let proof = FileProof {
        bytes: row.size.try_into().map_err(unproved)?,
        sha256: row.sha256.as_slice().try_into().map_err(unproved)?,
    };
    let backup = StoredObject {
        locator: crate::backend::Locator::new(bucket, &row.locator)?,
        proof,
    };
    Ok(ManifestObject {
        id: row.object_id,
        source: row.source_locator.0,
        backup,
    })
}
