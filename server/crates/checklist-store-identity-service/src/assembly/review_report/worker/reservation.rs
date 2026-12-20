//! Reserve a review report's staged upload, reusing the upload already recorded for its binding.

use super::*;

pub(super) struct UploadReservation<'a> {
    pub(super) objects: &'a Objects,
    pub(super) project: &'a str,
    pub(super) issuer: &'a Issuer<'a>,
    pub(super) binding: &'a str,
    pub(super) operation: Uuid,
    pub(super) target: String,
    pub(super) report: &'a review::Report<'a>,
}
pub(super) async fn reserve_report_upload(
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
