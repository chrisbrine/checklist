use super::{
    Record,
    deletion::deletion_items,
    jobs::{cleanup_history, insert_items},
};
use crate::importer::{
    Error, Result,
    bundle::{Line, integer},
    canonical,
    project::read_projected_line,
    project::{opt_pg_text, pg_text},
};
use sqlx::PgConnection;

pub(super) struct DescriptorPages<'a> {
    job: &'a str,
    project: &'a str,
    pub(super) generation: &'a str,
    prefix: &'a str,
    pub(super) count: i64,
}

impl<'a> DescriptorPages<'a> {
    pub(super) fn from_record(record: &Record<'a>) -> Result<Option<Self>> {
        let parent = record.body;
        let Some(generation) = opt_pg_text(&parent["descriptor_page_generation"])? else {
            return Ok(None);
        };
        let count = integer(&parent["descriptor_count"])?;
        if count < 0
            || parent["objects"]
                .as_array()
                .is_none_or(|rows| !rows.is_empty())
        {
            return Err(Error::Conflict(
                "paged job descriptor count or inline objects",
            ));
        }
        Ok(Some(Self {
            job: record.id,
            project: record
                .project
                .ok_or(Error::Unproved("scoped descriptor pages"))?,
            generation,
            prefix: pg_text(&parent["descriptor_page_prefix"])?,
            count,
        }))
    }

    pub(super) async fn project(&self, db: &mut PgConnection, media: bool) -> Result<()> {
        let mut offset = 0;
        while offset < self.count {
            let id = format!("{}{offset:016x}", self.prefix);
            let line = load_page(db, &id).await?;
            let page = Record::new(&line)?;
            self.require_page(&page, offset)?;
            let body = page.body;
            if !media && !body["media_initial_files"].is_null() {
                return Err(Error::Conflict(
                    "non-media descriptor page with a media reply",
                ));
            }
            let count = if media {
                deletion_items(
                    db,
                    self.job,
                    offset,
                    &body["objects"],
                    &body["media_initial_files"],
                )
                .await?
            } else {
                insert_items(db, self.job, "objects", offset, &body["objects"]).await?
            };
            if !(1..=self.count - offset).contains(&count) {
                return Err(Error::Conflict("invalid descriptor page length"));
            }
            self.record_page(db, &id, offset, count).await?;
            offset += count;
        }
        Ok(())
    }

    fn require_page(&self, page: &Record<'_>, offset: i64) -> Result<()> {
        let body = page.body;
        if page.project != Some(self.project)
            || body["cause"] != "descriptor_page"
            || body["page_parent"] != self.job
            || body["page_generation"] != self.generation
            || integer(&body["page_offset"])? != offset
        {
            return Err(Error::Conflict(
                "descriptor page scope, offset or generation",
            ));
        }
        Ok(())
    }

    async fn record_page(
        &self,
        db: &mut PgConnection,
        id: &str,
        offset: i64,
        count: i64,
    ) -> Result<()> {
        let (watermark, retry) = cleanup_history(db, id).await?;
        sqlx::query(
            "INSERT INTO checklist.storage_job_descriptor_pages
             (project_id,job_id,page_id,page_generation,first_item,item_count,
              legacy_backup_seen_rowid,legacy_copy_retry_consumed) VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
        ).bind(self.project).bind(self.job).bind(id).bind(self.generation).bind(offset)
            .bind(i32::try_from(count).map_err(|_| Error::Invalid("descriptor page size"))?)
            .bind(watermark).bind(retry).execute(db).await?;
        Ok(())
    }
}

async fn load_page(db: &mut PgConnection, id: &str) -> Result<Line> {
    let identity = canonical(&("records", [id]))?;
    let raw: Vec<u8> = sqlx::query_scalar(
        "SELECT line FROM checklist.move_import_rows
         WHERE part='records/records--storage_job.ndjson' AND identity=$1",
    )
    .bind(identity)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unproved("missing deletion descriptor page"))?;
    read_projected_line(&raw)
}
