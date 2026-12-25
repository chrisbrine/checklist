use super::*;

impl BackupWorker {
    pub(super) async fn export(&self, operation: &mut PrivateOperation<'_>) -> Result<(), Error> {
        let ReceiptBody::Inline(intent) = operation.intent() else {
            return Err(Error::Conflict);
        };
        let request: ExportRequest =
            serde_json::from_value(intent["args"].clone()).map_err(|_| Error::InvalidInput)?;
        let generation = request.backup_id.to_string();
        let project = operation.project().ok_or(Error::Unauthorized)?;
        let source: Vec<u8> = operation
            .stage(async |db| {
                sqlx::query_scalar(
                    "SELECT manifest_sha256::bytea FROM checklist.backup_generations
                WHERE id=$1 AND state='complete' AND verified_at IS NOT NULL",
                )
                .bind(&generation)
                .fetch_optional(db)
                .await?
                .ok_or(Error::NotFound)
            })
            .await?;
        let source = source.try_into().map_err(|_| Error::RetentionUnproved)?;
        let projection = match projection_spool(&self.scratch, request.backup_id, project) {
            Ok(projection) => projection,
            Err(checklist_object_operations::StorageError::Missing) => {
                return operation
                    .finish(async |_| {
                        Ok(TransactionWork::new(Terminal::Failure {
                            code: "PORTABLE_PROJECTION_REQUIRED".into(),
                            body: None,
                        }))
                    })
                    .await;
            }
            Err(_) => return Err(Error::Fenced),
        };
        let directory = self.scratch.join(operation.id().to_string());
        create_generation_dir(&directory)?;
        let spool = directory.join(format!("{}.part", Uuid::new_v4()));
        let export = self
            .portable
            .prepare(operation.id(), source, &spool, projection);
        let result = renew_during(export, async || operation.renew().await)
            .await?
            .map_err(|_| Error::EffectRequiresReconciliation);
        match tokio::fs::remove_file(&spool).await {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(_) => eprintln!("private portable spool retirement deferred"),
        }
        let prepared = result?;
        operation
            .finish(async move |db| {
                checklist_api_objects::object_retention::finish_export(db, &prepared).await
            })
            .await
    }
}
