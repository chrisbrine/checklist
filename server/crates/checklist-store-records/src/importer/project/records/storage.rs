use super::Record;
use crate::importer::{
    Importer, Result,
    bundle::Line,
    project::{Page, Target, epic_proof},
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
    epic_proof(db, "record", record.id, record.project, row, record.body).await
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
