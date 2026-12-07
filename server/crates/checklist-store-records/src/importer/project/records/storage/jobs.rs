use super::{Record, pages::DescriptorPages};
use crate::importer::project::sql_json;
use crate::importer::project::target::{Target, WriteQuery as _};
use crate::importer::{
    Error, Result,
    bundle::integer,
    digest_text,
    project::{
        opt_pg_text, pg_text,
        receipts::{optional_time, read_metadata},
        split,
    },
};
use checklist_move_json::archive::{ArchiveTotals, archive_totals, descriptor_size};
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub(super) struct Job<'a> {
    pub(super) kind: &'a str,
    pub(super) state: &'a str,
    pub(super) ticket: Option<&'a str>,
    pub(super) round: Option<&'a str>,
    pub(super) generation: Option<&'a str>,
    pub(super) item_count: Option<i64>,
    pub(super) archive: Option<ArchiveTotals>,
}

impl Job<'_> {
    pub(super) async fn insert(
        &self,
        db: &mut Target<'_>,
        record: &Record<'_>,
        details: &Value,
    ) -> Result<()> {
        let body = record.body;
        let parent = opt_pg_text(&body["parent_principal"])?;
        let command = opt_pg_text(&body["parent_command_id"])?;
        if parent.is_some() != command.is_some() {
            return Err(Error::Unproved("complete storage command lineage"));
        }
        let (watermark, retry) = cleanup_history(db, record.id).await?;
        let (inline, payload) = split(db, details).await?;
        let created =
            optional_time(&body["created_at"])?.or(archive_time(&body["enqueued_at_ms"])?);
        let archive = self.archive.as_ref();
        sqlx::query(include_str!("statements/insert_insert_storage_jobs.sql"))
            .bind(record.id)
            .bind(record.project)
            .bind(self.ticket)
            .bind(opt_pg_text(&body["cause"])?)
            .bind(self.round)
            .bind(self.generation)
            .bind(record.ordinal.filter(|_| self.round.is_some()))
            .bind(record.revision)
            .bind(self.kind)
            .bind(self.state)
            .bind(parent)
            .bind(command)
            .bind(created)
            .bind(optional_time(&body["updated_at"])?)
            .bind(optional_time(&body["completed_at"])?)
            .bind(inline)
            .bind(payload)
            .bind(watermark)
            .bind(retry)
            .bind(sql_json(body))
            .bind(archive.map(|totals| totals.selected))
            .bind(archive.map(|totals| totals.retained))
            .bind(archive.map(|totals| totals.cleared))
            .bind(self.item_count)
            .bind(archive.map(|totals| totals.items))
            .bind(archive.map(|totals| totals.processed))
            .write(db)
            .await?;
        Ok(())
    }
}

pub(in crate::importer::project::records) async fn project_job(
    db: &mut Target<'_>,
    record: &Record<'_>,
    cleanup: bool,
) -> Result<()> {
    let body = record.body;
    let source_state = pg_text(&body["state"])?;
    let state = match source_state {
        "complete" | "completed" | "canceled" | "cancelled" | "failed" | "retired"
        | "trash_complete" | "finalized" | "suspended" => source_state,
        _ => "quarantined",
    };
    let pages = DescriptorPages::from_record(record)?;
    let details = cleanup.then(|| archive_details(body)).transpose()?;
    let items = if cleanup { "originals" } else { "items" };
    Job {
        kind: if cleanup {
            "archive_cleanup"
        } else {
            pg_text(&body["kind"])?
        },
        state,
        ticket: opt_pg_text(&body["task_id"])?,
        round: None,
        generation: pages.as_ref().map(|pages| pages.generation),
        item_count: pages.as_ref().map(|pages| pages.count),
        archive: cleanup
            .then(|| archive_totals(&body["items"]))
            .transpose()?,
    }
    .insert(db, record, details.as_ref().unwrap_or(body))
    .await?;
    if let Some(pages) = pages {
        pages.project(db, false).await?;
    } else if !body["objects"].is_null() {
        insert_items(db, record.id, "objects", 0, &body["objects"]).await?;
    }
    if !body["items"].is_null() {
        insert_items(db, record.id, items, 0, &body["items"]).await?;
    }
    Ok(())
}

fn archive_time(value: &Value) -> Result<Option<OffsetDateTime>> {
    if value.is_null() {
        return Ok(None);
    }
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(integer(value)?) * 1_000_000)
        .map(Some)
        .map_err(|_| Error::Invalid("archive cleanup timestamp"))
}

fn archive_details(body: &Value) -> Result<Value> {
    let mut details = body.clone();
    if let Some(preview) = body.get("preview_id") {
        details["cleanup_preview_id"] = preview.clone();
    }
    if let Some(deadline) = archive_time(&body["not_before_ms"])? {
        details["not_before"] = json!(
            deadline
                .format(&Rfc3339)
                .map_err(|_| Error::Invalid("archive cleanup deadline"))?
        );
    }
    Ok(details)
}

pub(super) async fn insert_items(
    db: &mut Target<'_>,
    job: &str,
    section: &str,
    offset: i64,
    value: &Value,
) -> Result<i64> {
    let items = value
        .as_array()
        .ok_or(Error::Invalid("ordered storage descriptors"))?;
    for (index, descriptor) in items.iter().enumerate() {
        let state = descriptor["state"]
            .as_str()
            .or(descriptor["status"].as_str());
        insert_item(db, job, section, offset + index as i64, state, descriptor).await?;
    }
    Ok(items.len() as i64)
}

pub(super) async fn insert_item(
    db: &mut Target<'_>,
    job: &str,
    section: &str,
    ordinal: i64,
    state: Option<&str>,
    descriptor: &Value,
) -> Result<()> {
    if !descriptor.is_object() {
        return Err(Error::Invalid("storage descriptor fields"));
    }
    let digest = opt_pg_text(&descriptor["sha256"])?
        .map(digest_text)
        .transpose()?;
    let reason = descriptor["reason"]
        .as_str()
        .or(descriptor["failure_code"].as_str());
    sqlx::query(
        "INSERT INTO checklist.storage_job_items (job_id,section,ordinal,state,reason,size,sha256,descriptor)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
    ).bind(job).bind(section).bind(ordinal).bind(state).bind(reason)
        .bind(descriptor_size(descriptor)?).bind(digest.as_ref().map(|sha| &sha[..]))
        .bind(sql_json(descriptor)).write(db).await?;
    db.save_item(section, descriptor)
}

pub(super) async fn cleanup_history(db: &mut Target<'_>, id: &str) -> Result<(Option<i64>, bool)> {
    let seen = read_metadata(
        db,
        "ticket-cleanup-backup-seen",
        &format!("ticket-cleanup-backup-seen:{id}"),
    )
    .await?
    .as_ref()
    .map(integer)
    .transpose()?;
    let retry = read_metadata(
        db,
        "ticket-cleanup-copy-retry-seen",
        &format!("ticket-cleanup-copy-retry-seen:{id}"),
    )
    .await?
    .is_some();
    Ok((seen, retry))
}

#[cfg(test)]
mod tests {
    use super::archive_totals;
    use serde_json::json;

    #[test]
    fn archive_totals_keep_legacy_original_sizes_and_settlement() {
        let totals = archive_totals(&json!([
            {"state":"removed","logical_bytes":"9007199254740993"},
            {"state":"already_missing","logical_bytes":11},
            {"state":"held","logical_bytes":13},
            {"state":"suspended","logical_bytes":17},
            {"state":"canceled","logical_bytes":19},
            {"state":"waiting","logical_bytes":23},
        ]))
        .unwrap();
        assert_eq!(totals.selected, 9_007_199_254_740_993 + 83);
        assert_eq!(totals.retained, 30);
        assert_eq!(totals.cleared, 9_007_199_254_740_993);
        assert_eq!((totals.items, totals.processed), (6, 3));
        assert!(
            archive_totals(&json!([
                {"state":"removed","logical_bytes":"9223372036854775807"},
                {"state":"waiting","logical_bytes":1},
            ]))
            .is_err()
        );
    }
}
