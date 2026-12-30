//! Backup worker terminal database callbacks (capture, portable export, and prune completion).

use checklist_domain::identity::Digest;
use checklist_object_recovery::{
    backups::{PreparedExport, VerifiedCapture, VerifiedRetirement},
    cleanup,
};
use checklist_store_admission::{ReceiptBody, Terminal, TransactionWork};
use checklist_store_backup_records::{Retirement, VerifiedBackup};
use checklist_store_core::Error;
use checklist_store_runtime::backup_records::publish_verified_backup;
use sqlx::PgConnection;
use uuid::Uuid;

pub async fn finish_capture(
    db: &mut PgConnection,
    operation: Uuid,
    verified: VerifiedCapture,
) -> Result<TransactionWork<Terminal>, Error> {
    let worker_project: Option<Option<String>> = sqlx::query_scalar(
        "SELECT o.project_id::text FROM checklist.operations o
         JOIN checklist.internal_receipts r ON r.id='operation-authority:'||o.id::text
            AND r.family='operation_authority'
         WHERE o.id=$1 AND r.details#>>'{identity,kind}'='agent_session'",
    )
    .bind(operation)
    .fetch_optional(&mut *db)
    .await?;
    if let Some(project) = worker_project {
        checklist_store_backup_records::require_worker_storage_policy(
            db,
            project.as_deref().ok_or(Error::Unauthorized)?,
        )
        .await?;
    }
    checklist_store_backup_records::lock(db).await?;
    let exact: bool = sqlx::query_scalar(include_str!("verify_capture.sql"))
        .bind(operation.to_string())
        .bind(verified.manifest_object)
        .bind(verified.manifest_sha256.as_slice())
        .bind(verified.object_count)
        .fetch_one(&mut *db)
        .await?;
    if !exact {
        return Err(Error::RetentionUnproved);
    }
    publish_verified_backup(
        db,
        operation,
        VerifiedBackup {
            manifest_object: verified.manifest_object,
            manifest_sha256: Digest::from_slice(&verified.manifest_sha256)?,
            object_count: verified.object_count,
            logical_bytes: verified.logical_bytes,
            captured_project_ids: verified.captured_project_ids,
            object_manifest_digest: Some(Digest::from_slice(&verified.object_manifest_digest)?),
            telemetry: serde_json::to_value(&verified.telemetry).ok(),
        },
    )
    .await
}

pub async fn finish_export(
    db: &mut PgConnection,
    export: &PreparedExport,
) -> Result<TransactionWork<Terminal>, Error> {
    let receipt = export.publish(db).await.map_err(store_error)?;
    let data = serde_json::to_value(receipt).map_err(|_| Error::Conflict)?;
    Ok(TransactionWork::new(Terminal::Success(
        ReceiptBody::Inline(data),
    )))
}

pub async fn finish_prune(db: &mut PgConnection, proof: VerifiedRetirement) -> Result<(), Error> {
    let (generation, intent) = proof.into_binding();
    checklist_store_backup_records::finish_retirement(
        db,
        &Retirement {
            backup_id: generation.to_string(),
            intent,
        },
    )
    .await
}

pub(crate) fn store_error(error: cleanup::Error) -> Error {
    match error {
        cleanup::Error::Database(error) => Error::from(error),
        cleanup::Error::Forbidden => Error::Unauthorized,
        cleanup::Error::Missing => Error::NotFound,
        cleanup::Error::CursorReset => Error::CursorReset,
        cleanup::Error::Unproved => Error::RetentionUnproved,
        _ => Error::Conflict,
    }
}
