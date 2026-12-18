use super::Record;
use crate::importer::{
    Importer, Result,
    bundle::Line,
    project::{
        Page, Target,
        epic::{epic_references, unproven},
    },
};
use sqlx::{Postgres, Transaction};

mod deletion;
pub(super) mod jobs;
mod media_links;
mod pages;
mod references;

impl Importer {
    pub(in crate::importer::project) async fn project_storage(
        &self,
        tx: &mut Transaction<'_, Postgres>,
    ) -> Result<()> {
        self.project_references(tx).await?;
        media_links::project(tx).await?;
        sqlx::raw_sql(include_str!("storage/artifact_links.sql"))
            .execute(&mut **tx)
            .await?;
        self.project_holds(tx).await?;
        self.project_storage_jobs(tx).await?;
        self.project_cleanup_previews(tx).await?;
        self.project_cleanup_metadata(tx).await?;
        sqlx::raw_sql(include_str!("storage/cleanup_links.sql"))
            .execute(&mut **tx)
            .await?;
        sqlx::query(include_str!(
            "statements/project_storage_update_objects.sql"
        ))
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    async fn project_storage_jobs(&self, tx: &mut Transaction<'_, Postgres>) -> Result<()> {
        Page::new("records/records--storage_job.ndjson")
            .each(tx, async |db, row| {
                let record = Record::new(&row)?;
                project_storage_row(&mut Target::Live(db), &row, &record).await
            })
            .await
    }
}

pub(super) async fn project_storage_row(
    db: &mut Target<'_>,
    row: &Line,
    record: &Record<'_>,
) -> Result<()> {
    match record.body["cause"].as_str() {
        Some("media_round_delete") => deletion::project_deletion(db, record).await?,
        Some("descriptor_page") => return Ok(()),
        _ if record.body["kind"] == "archive_cleanup_cursor" => return Ok(()),
        _ => jobs::project_job(db, record, false).await?,
    }
    storage_job_proof(db, row, record).await
}

/// The Epic proof of a record stored in `storage_jobs` (CL-706). The structural
/// index leaves storage jobs out: no trigger writes or clears a source row named
/// by their ID, and the retention proof matches their current documents itself.
/// This walk reads the whole body and indexes every Epic it names, so a source
/// `payload_too_large` attestation would only leave a row that nothing could
/// resolve or clear. An `invalid_payload` source still records its row.
pub(super) async fn storage_job_proof(
    db: &mut Target<'_>,
    row: &Line,
    record: &Record<'_>,
) -> Result<()> {
    let reason = storage_job_reason(row, record.body);
    let source = ("record", record.id, record.project);
    epic_references(db, source, reason, record.body).await
}

/// `unproven` without the size attestation, which a storage job never needs.
fn storage_job_reason<'a>(row: &'a Line, body: &serde_json::Value) -> Option<&'a str> {
    unproven(row, body).filter(|reason| *reason != "payload_too_large")
}

pub(in crate::importer::project) async fn check_reference(
    db: &mut Target<'_>,
    entry: &crate::importer::bundle::Managed,
    captured: time::OffsetDateTime,
) -> Result<()> {
    let last = &mut references::LastSource::default();
    let row = references::reference_row(db, entry, uuid::Uuid::nil(), last).await?;
    references::insert_rows(db, row.as_slice(), "preflight", captured).await
}

pub(super) use media_links::check_row as check_media_links;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn line(status: &str) -> Line {
        Line {
            body: Value::Null,
            disposition: "retained".into(),
            key: Vec::new(),
            revision: Value::Null,
            source_epic_payload: status.into(),
            source_ordinal: Value::Null,
        }
    }

    #[test]
    fn storage_jobs_record_only_invalid_payloads_as_unproven() {
        let body = json!({"kind": "ticket_object_delete"});
        let oversized = line("payload_too_large");
        assert_eq!(storage_job_reason(&oversized, &body), None);
        assert_eq!(storage_job_reason(&line("valid"), &body), None);
        let invalid = line("invalid_payload");
        assert_eq!(storage_job_reason(&invalid, &body), Some("invalid_payload"));
        let status_only = json!({"status_only": true});
        assert_eq!(
            storage_job_reason(&oversized, &status_only),
            Some("invalid_payload")
        );
        // Records in indexed tables keep the source's size attestation.
        assert_eq!(unproven(&oversized, &body), Some("payload_too_large"));
    }
}
