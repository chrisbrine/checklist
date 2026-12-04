use super::Record;
use crate::importer::{
    Importer, Result,
    project::{Page, epic_proof},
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
        for entry in &self.bundle.managed {
            self.project_reference(tx, entry).await?;
        }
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
        sqlx::query(
            "UPDATE checklist.objects o SET retain_until=t.closed_at + make_interval(days=>p.closed_days)
             FROM checklist.tickets t JOIN checklist.projects p ON p.id=t.project_id
             LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
             WHERE o.project_id=t.project_id AND o.ticket_id=t.id AND o.bucket_role='managed'
               AND t.closed_at IS NOT NULL AND (t.purged OR s.category IN ('done','completed','canceled','cancelled'))",
        ).execute(&mut **tx).await?;
        Ok(())
    }

    async fn project_storage_jobs(&self, tx: &mut Transaction<'_, Postgres>) -> Result<()> {
        let mut page = Page::new("records/records--storage_job.ndjson");
        while let Some(lines) = page.next(tx).await? {
            for row in lines {
                let record = Record::new(&row)?;
                match record.body["cause"].as_str() {
                    Some("media_round_delete") => self.project_deletion(tx, &record).await?,
                    Some("descriptor_page") => continue,
                    _ if record.body["kind"] == "archive_cleanup_cursor" => continue,
                    _ => jobs::project_job(tx, &record, false).await?,
                }
                epic_proof(tx, "record", record.id, record.project, &row, record.body).await?;
            }
        }
        Ok(())
    }
}
