use super::{
    Record,
    deletion::deletion_items,
    jobs::{cleanup_history, insert_items},
    media_links::lookup,
};
use crate::importer::project::target::{Target, WriteQuery as _};
use crate::importer::{
    Error, Result,
    bundle::{Line, integer},
    project::{opt_pg_text, pg_text},
};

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

    pub(super) async fn project(&self, db: &mut Target<'_>, media: bool) -> Result<()> {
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
        db: &mut Target<'_>,
        id: &str,
        offset: i64,
        count: i64,
    ) -> Result<()> {
        let (watermark, retry) = cleanup_history(db, id).await?;
        sqlx::query(include_str!(
            "statements/record_page_insert_storage_job_descriptor_pages.sql"
        ))
        .bind(self.project)
        .bind(self.job)
        .bind(id)
        .bind(self.generation)
        .bind(offset)
        .bind(i32::try_from(count).map_err(|_| Error::Invalid("descriptor page size"))?)
        .bind(watermark)
        .bind(retry)
        .write(db)
        .await?;
        Ok(())
    }
}

async fn load_page(db: &mut Target<'_>, id: &str) -> Result<Line> {
    lookup(db, "storage_job", id)
        .await?
        .ok_or(Error::Unproved("missing deletion descriptor page"))
}
