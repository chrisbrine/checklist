use super::*;

impl BackupWorker {
    pub(super) async fn export(&self, operation: &mut PrivateOperation<'_>) -> Result<(), Error> {
        let (request, project) = parse_export_intent(operation)?;
        let source = load_verified_source(operation, &request.backup_id.to_string()).await?;
        let Some(projection) = self.open_projection(operation, request.backup_id, &project).await?
        else {
            return Ok(());
        };
        let prepared = self.prepare_export(operation, source, projection).await?;
        operation
            .finish(async move |db| {
                checklist_api_objects::object_retention::finish_export(db, &prepared).await
            })
            .await
    }

    async fn open_projection(
        &self,
        operation: &mut PrivateOperation<'_>,
        backup_id: Uuid,
        project: &str,
    ) -> Result<
        Option<
            impl Iterator<
                Item = Result<
                    checklist_object_recovery::backups::PortablePart,
                    checklist_object_operations::StorageError,
                >,
            > + use<>,
        >,
        Error,
    > {
        match projection_spool(&self.scratch, backup_id, project) {
            Ok(projection) => Ok(Some(projection)),
            Err(checklist_object_operations::StorageError::Missing) => {
                operation
                    .finish(async |_| {
                        Ok(TransactionWork::new(Terminal::Failure {
                            code: "PORTABLE_PROJECTION_REQUIRED".into(),
                            body: None,
                        }))
                    })
                    .await?;
                Ok(None)
            }
            Err(_) => Err(Error::Fenced),
        }
    }

    async fn prepare_export(
        &self,
        operation: &mut PrivateOperation<'_>,
        source: [u8; 32],
        projection: impl IntoIterator<
            Item = Result<
                checklist_object_recovery::backups::PortablePart,
                checklist_object_operations::StorageError,
            >,
        >,
    ) -> Result<checklist_object_recovery::backups::PreparedExport, Error> {
        let directory = self.scratch.join(operation.id().to_string());
        create_generation_dir(&directory)?;
        let spool = directory.join(format!("{}.part", Uuid::new_v4()));
        let export = self.portable.prepare(operation.id(), source, &spool, projection);
        let result = renew_during(export, async || operation.renew().await)
            .await?
            .map_err(|_| Error::EffectRequiresReconciliation);
        match tokio::fs::remove_file(&spool).await {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(_) => eprintln!("private portable spool retirement deferred"),
        }
        result
    }
}

fn parse_export_intent(
    operation: &PrivateOperation<'_>,
) -> Result<(ExportRequest, String), Error> {
    let ReceiptBody::Inline(intent) = operation.intent() else {
        return Err(Error::Conflict);
    };
    let request: ExportRequest =
        serde_json::from_value(intent["args"].clone()).map_err(|_| Error::InvalidInput)?;
    let project = operation.project().ok_or(Error::Unauthorized)?.to_owned();
    Ok((request, project))
}

async fn load_verified_source(
    operation: &mut PrivateOperation<'_>,
    generation: &str,
) -> Result<[u8; 32], Error> {
    let source: Vec<u8> = operation
        .stage(async |db| {
            sqlx::query_scalar(
                "SELECT manifest_sha256::bytea FROM checklist.backup_generations
                WHERE id=$1 AND state='complete' AND verified_at IS NOT NULL",
            )
            .bind(generation)
            .fetch_optional(db)
            .await?
            .ok_or(Error::NotFound)
        })
        .await?;
    source.try_into().map_err(|_| Error::RetentionUnproved)
}
