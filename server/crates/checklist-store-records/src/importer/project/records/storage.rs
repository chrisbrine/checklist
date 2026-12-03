use super::Record;
use crate::importer::{
    Error, Importer, Result,
    project::{Page, epic_proof},
};
use serde_json::Value;
use sqlx::{PgConnection, Postgres, Transaction};

mod deletion;
mod references;

impl Importer {
    pub(in crate::importer::project) async fn project_storage(
        &self,
        tx: &mut Transaction<'_, Postgres>,
    ) -> Result<()> {
        for entry in &self.bundle.managed {
            self.project_reference(tx, entry).await?;
        }
        self.project_holds(tx).await?;
        let mut page = Page::new("records/records--storage_job.ndjson");
        while let Some(lines) = page.next(tx).await? {
            for row in lines {
                let record = Record::new(&row)?;
                match record.body["cause"].as_str() {
                    Some("media_round_delete") => self.project_deletion(tx, &record).await?,
                    Some("descriptor_page") => continue,
                    _ if record.body["kind"] == "archive_cleanup_cursor" => continue,
                    _ => self.project_job(tx, &record).await?,
                }
                epic_proof(tx, "record", record.id, record.project, &row, record.body).await?;
            }
        }
        self.project_cleanup_previews(tx).await?;
        self.project_cleanup_metadata(tx).await?;
        sqlx::query(
            "UPDATE checklist.objects o SET retain_until=t.closed_at + make_interval(days=>p.closed_days)
             FROM checklist.tickets t JOIN checklist.projects p ON p.id=t.project_id
             LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
             WHERE o.project_id=t.project_id AND o.ticket_id=t.id AND o.bucket_role='managed'
               AND t.closed_at IS NOT NULL AND (t.purged OR s.category IN ('done','completed','canceled','cancelled'))",
        ).execute(&mut **tx).await?;
        Ok(())
    }
}

pub(super) async fn insert_items(
    db: &mut PgConnection,
    job: &str,
    section: &str,
    offset: i64,
    value: &Value,
) -> Result<i64> {
    let items = value
        .as_array()
        .ok_or(Error::Invalid("ordered media descriptors"))?;
    for (index, descriptor) in items.iter().enumerate() {
        if !descriptor.is_object() {
            return Err(Error::Invalid("media descriptor fields"));
        }
        sqlx::query(
            "INSERT INTO checklist.storage_job_items (job_id,section,ordinal,state,reason,descriptor)
             VALUES ($1,$2,$3,$4,$5,$6)",
        ).bind(job).bind(section).bind(offset+index as i64)
            .bind(descriptor["state"].as_str().or(descriptor["status"].as_str()))
            .bind(descriptor["reason"].as_str()).bind(descriptor).execute(&mut *db).await?;
    }
    Ok(items.len() as i64)
}
