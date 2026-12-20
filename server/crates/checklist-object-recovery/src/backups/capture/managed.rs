use super::{CaptureEffect, Captures, Error, Res, manifest::ManifestWriter};
use checklist_object_delta::incremental::{
    CaptureMetadata, SealSummary, seal_incremental_objects, stream_manifest_pages,
};
use sqlx::PgConnection;
use tokio::io::AsyncWrite;
use uuid::Uuid;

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
