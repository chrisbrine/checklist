use super::*;
use checklist_object_operations::uploads::{
    Commit, ReportCommit, ReportReservation, ReportStage, VerifiedReportStage,
};
use checklist_object_recovery::cleanup::UploadQuotaCleanup;
use checklist_store_admission::{OperationRun, queues::Lease};

struct ReportIntent<'a> {
    report: review::Report<'a>,
    target: &'a str,
    command: Uuid,
    binding: String,
}
struct ReportCopy<'a> {
    upload: Uuid,
    command: Uuid,
    verified: Option<&'a VerifiedReportStage>,
}
type StageFuture<'a, T> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<T, Error>> + Send + 'a>>;

enum ReportProgress {
    Finished,
    Deferred,
}

enum StagedBytes {
    Verified(Option<VerifiedReportStage>),
    Deferred,
}

impl ReportService<'_> {
    pub(super) async fn drive_report(
        &self,
        input: ReportRun<'_>,
        receipt: Receipt,
    ) -> Result<Receipt, ReadError> {
        let ReceiptOutcome::Operation(operation) = &receipt.outcome else {
            return Ok(receipt);
        };
        if !matches!(
            operation.state,
            OperationState::Queued | OperationState::Running
        ) {
            return Ok(receipt);
        }
        let Some(mut lease) = self
            .admission
            .claim_exact_operation_job(operation.id, METHOD)
            .await?
        else {
            return Ok(receipt);
        };
        let scope = input.scope();
        let caller = caller(input.subject);
        let policy = input.policy(self.read.credentials);
        let run = self
            .admission
            .start_resumable_operation(caller, scope, operation.id, &lease, &policy)
            .await?;
        match self
            .drive_upload(&input, &run, &mut lease, operation.id, &receipt)
            .await?
        {
            ReportProgress::Deferred => Ok(receipt),
            ReportProgress::Finished => Ok(self
                .fresh_receipt(input.access, input.project, &receipt.command_id)
                .await?),
        }
    }
    async fn drive_upload(
        &self,
        input: &ReportRun<'_>,
        run: &OperationRun,
        lease: &mut Lease,
        operation: Uuid,
        receipt: &Receipt,
    ) -> Result<ReportProgress, ReadError> {
        let intent = report_intent(run, receipt, operation, input.args)?;
        let (upload, staged) = self
            .stage_report_upload(input, run, lease, operation, &intent)
            .await?;
        let verified = match stage_report_bytes(
            self.admission,
            input.objects,
            lease,
            staged,
            intent.report.bytes,
        )
        .await?
        {
            StagedBytes::Verified(verified) => verified,
            StagedBytes::Deferred => return Ok(ReportProgress::Deferred),
        };
        self.admission.renew_job(lease).await?;
        let commit = self
            .claim_report_copy(
                input,
                run,
                lease,
                ReportCopy {
                    upload,
                    command: intent.command,
                    verified: verified.as_ref(),
                },
            )
            .await?;
        let copy = tokio::time::timeout(Duration::from_secs(18), input.objects.copy(&commit)).await;
        let Ok(Ok(copy)) = copy else {
            self.admission.defer_job(lease).await?;
            return Ok(ReportProgress::Deferred);
        };
        self.admission.renew_job(lease).await?;
        self.finish_report(input, run, lease, upload, copy).await?;
        Ok(ReportProgress::Finished)
    }
    async fn stage_report_upload(
        &self,
        input: &ReportRun<'_>,
        run: &OperationRun,
        lease: &Lease,
        operation: Uuid,
        intent: &ReportIntent<'_>,
    ) -> Result<(Uuid, Option<ReportStage>), ReadError> {
        let ReportRun {
            access: _,
            project,
            args,
            objects,
            archives,
            subject,
            grant_generation: _,
        } = *input;
        let scope = input.scope();
        let caller = caller(subject);
        let issuer = issuer(subject);
        let cleanup = UploadQuotaCleanup::inspect(objects, project, &issuer)
            .await
            .map_err(object_error)?;
        let policy = input.policy(self.read.credentials);
        let report = &intent.report;
        let target = intent.target;
        let command = intent.command;
        let binding = &intent.binding;
        let result = self
            .admission
            .stage_running_operation((caller, scope), run, lease, &policy, async move |db| {
                let stage: StageFuture<'_, (Uuid, Option<ReportStage>)> = Box::pin(async move {
                    let prepared = review::prepare(db, project, METHOD, args)
                        .await
                        .map_err(store_error)?
                        .with_archives(archives.clone());
                    let current = review::report_target(db, &prepared, args, &actor(subject))
                        .await
                        .map_err(store_error)?;
                    check_report_target(&current, target)?;
                    let upload = reserve_report_upload(
                        db,
                        UploadReservation {
                            objects,
                            project,
                            issuer: &issuer,
                            binding,
                            operation,
                            target: current,
                            report,
                        },
                        cleanup,
                    )
                    .await?;
                    let staged = objects
                        .prepare_report_stage(db, project, &issuer, upload, command)
                        .await
                        .map_err(object_error)?;
                    Ok((upload, staged))
                });
                stage.await
            })
            .await?;
        Ok(result)
    }
    async fn claim_report_copy(
        &self,
        input: &ReportRun<'_>,
        run: &OperationRun,
        lease: &Lease,
        copy: ReportCopy<'_>,
    ) -> Result<Commit, ReadError> {
        let ReportRun {
            access: _,
            project,
            args: _,
            objects,
            archives: _,
            subject,
            grant_generation: _,
        } = *input;
        let scope = input.scope();
        let caller = caller(subject);
        let issuer = issuer(subject);
        let policy = input.policy(self.read.credentials);
        let ReportCopy {
            upload,
            command,
            verified,
        } = copy;
        let commit = self
            .admission
            .stage_running_operation((caller, scope), run, lease, &policy, async move |db| {
                let stage: StageFuture<'_, Commit> = Box::pin(async move {
                    objects
                        .claim_report_commit(
                            db,
                            project,
                            &issuer,
                            ReportCommit { upload, command },
                            verified,
                        )
                        .await
                        .map_err(object_error)?;
                    objects
                        .prepare_commit(db, project, &issuer, upload, command)
                        .await
                        .map_err(object_error)
                });
                stage.await
            })
            .await?;
        Ok(commit)
    }
    async fn finish_report(
        &self,
        input: &ReportRun<'_>,
        run: &OperationRun,
        lease: &Lease,
        upload: Uuid,
        copy: CopyResult<'_>,
    ) -> Result<(), ReadError> {
        let ReportRun {
            access: _,
            project,
            args,
            objects,
            archives,
            subject,
            grant_generation: _,
        } = *input;
        let scope = input.scope();
        let caller = caller(subject);
        let issuer = issuer(subject);
        let policy = input.policy(self.read.credentials);
        self.admission
            .finish_operation((caller, scope), run, lease, &policy, async move |db| {
                let finish: StageFuture<'_, TransactionWork<Terminal>> = Box::pin(async move {
                    finish_report_attachment(
                        db,
                        ReportAttachment {
                            objects,
                            project,
                            issuer: &issuer,
                            args,
                            subject,
                            archives,
                            upload,
                        },
                        copy,
                    )
                    .await
                });
                finish.await
            })
            .await?;
        Ok(())
    }
}

impl ReportRun<'_> {
    fn scope(&self) -> Scope<'_> {
        Scope::Project {
            id: self.project,
            grant_generation: self.grant_generation,
        }
    }
    fn policy<'a>(&'a self, credentials: &'a CredentialsStore) -> RunningReport<'a> {
        RunningReport {
            credentials,
            access: self.access,
            subject: self.subject,
            project: self.project,
            args: self.args,
        }
    }
}

fn report_intent<'a>(
    run: &'a OperationRun,
    receipt: &Receipt,
    operation: Uuid,
    args: &'a Value,
) -> Result<ReportIntent<'a>, ReadError> {
    let ReceiptBody::Inline(intent) = &run.intent else {
        return Err(Error::Conflict.into());
    };
    let report = review::report_input(args)?;
    let target = intent["task_id"].as_str().ok_or(Error::Conflict)?;
    if intent["size"].as_u64() != Some(report.bytes.len() as u64)
        || intent["sha256"].as_str() != Some(&report.digest.to_string())
    {
        return Err(Error::Conflict.into());
    }
    let command = receipt.command_id.parse::<CommandId>()?.as_uuid();
    let binding = format!("review-report:{}", operation);
    Ok(ReportIntent {
        report,
        target,
        command,
        binding,
    })
}

async fn stage_report_bytes(
    admission: &AdmissionStore,
    objects: &Objects,
    lease: &Lease,
    staged: Option<ReportStage>,
    bytes: &[u8],
) -> Result<StagedBytes, ReadError> {
    if let Some(staged) = staged {
        match tokio::time::timeout(
            Duration::from_secs(12),
            objects.stage_report_bytes(staged, bytes),
        )
        .await
        {
            Ok(Ok(verified)) => Ok(StagedBytes::Verified(Some(verified))),
            _ => {
                admission.defer_job(lease).await?;
                Ok(StagedBytes::Deferred)
            }
        }
    } else {
        Ok(StagedBytes::Verified(None))
    }
}

struct UploadReservation<'a> {
    objects: &'a Objects,
    project: &'a str,
    issuer: &'a Issuer<'a>,
    binding: &'a str,
    operation: Uuid,
    target: String,
    report: &'a review::Report<'a>,
}
async fn reserve_report_upload(
    db: &mut PgConnection,
    input: UploadReservation<'_>,
    cleanup: Option<UploadQuotaCleanup>,
) -> Result<Uuid, Error> {
    let UploadReservation {
        objects,
        project,
        issuer,
        binding,
        operation,
        target,
        report,
    } = input;
    let previous: Option<Uuid> = sqlx::query_scalar("SELECT (details->>'upload_id')::uuid
                 FROM checklist.internal_receipts WHERE id=$1 AND family='review_report_upload' AND project_id=$2")
                .bind(binding).bind(project).fetch_optional(&mut *db).await?;
    if let Some(upload) = previous {
        return Ok(upload);
    }
    if let Some(cleanup) = cleanup {
        cleanup
            .reclaim(db, project, issuer, Some(&target))
            .await
            .map_err(object_error)?;
    }
    let upload = objects
        .reserve_report(
            db,
            project,
            issuer,
            ReportReservation {
                task: target,
                size: report.bytes.len() as u64,
                sha256: report.digest.to_string(),
            },
        )
        .await
        .map_err(object_error)?;
    sqlx::query("INSERT INTO checklist.internal_receipts(id,project_id,family,revision,subject_id,created_at,details)
                    VALUES($1,$2,'review_report_upload',1,$3,clock_timestamp(),jsonb_build_object('upload_id',$4::uuid))")
                  .bind(binding).bind(project).bind(operation.to_string()).bind(upload).execute(db).await?;
    Ok(upload)
}

fn check_report_target(current: &str, target: &str) -> Result<(), Error> {
    if current != target {
        return Err(Error::Conflict);
    }
    Ok(())
}
