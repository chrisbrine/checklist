use super::{Record, pages::DescriptorPages};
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
use serde_json::{Value, json};
use sqlx::PgConnection;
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
        db: &mut PgConnection,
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
        sqlx::query(
            "INSERT INTO checklist.storage_jobs
             (id,project_id,task_id,cause,media_round_id,descriptor_page_generation,storage_order,
              revision,kind,state,parent_principal,parent_command_id,created_at,updated_at,completed_at,
              details,legacy_payload_id,legacy_backup_seen_rowid,legacy_copy_retry_consumed,
              selected_bytes,retained_bytes,cleared_bytes,item_count,processed_count,last_error_code,summary)
             VALUES ($1,$2,$3,$4,$5,$6,COALESCE($7,nextval('checklist.record_storage_order')),
                     $8,$9,$10,$11,$12,$13,$14,$15,COALESCE($16,'{}'::jsonb),$17,$18,$19,
                     COALESCE(($20::jsonb->>'selected_bytes')::bigint,$21),
                     COALESCE(($20::jsonb->>'retained_bytes')::bigint,$22),
                     COALESCE(($20::jsonb->>'cleared_bytes')::bigint,$23),
                     COALESCE($24,($20::jsonb->>'item_count')::bigint,$25),
                     COALESCE(($20::jsonb->>'processed_count')::bigint,$26),$20::jsonb->>'last_error_code',
                     COALESCE(NULLIF($20::jsonb->'summary','null'::jsonb),'{}'::jsonb))",
        )
        .bind(record.id).bind(record.project).bind(self.ticket).bind(opt_pg_text(&body["cause"])?)
        .bind(self.round).bind(self.generation).bind(record.ordinal.filter(|_| self.round.is_some()))
        .bind(record.revision).bind(self.kind).bind(self.state).bind(parent).bind(command)
        .bind(created).bind(optional_time(&body["updated_at"])?).bind(optional_time(&body["completed_at"])?)
        .bind(inline).bind(payload).bind(watermark).bind(retry).bind(body)
        .bind(archive.map(|totals| totals.selected)).bind(archive.map(|totals| totals.retained))
        .bind(archive.map(|totals| totals.cleared)).bind(self.item_count)
        .bind(archive.map(|totals| totals.items)).bind(archive.map(|totals| totals.processed))
        .execute(db).await?;
        Ok(())
    }
}

pub(in crate::importer::project::records) async fn project_job(
    db: &mut PgConnection,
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

pub(super) struct ArchiveTotals {
    selected: i64,
    retained: i64,
    cleared: i64,
    items: i64,
    processed: i64,
}

fn archive_totals(items: &Value) -> Result<ArchiveTotals> {
    let items = items
        .as_array()
        .ok_or(Error::Invalid("archive cleanup originals"))?;
    let mut totals = ArchiveTotals {
        selected: 0,
        retained: 0,
        cleared: 0,
        items: items.len() as i64,
        processed: 0,
    };
    for item in items {
        let size = descriptor_size(item)?.ok_or(Error::Invalid("archive cleanup original size"))?;
        add_bytes(&mut totals.selected, size)?;
        match pg_text(&item["state"])? {
            "removed" => {
                add_bytes(&mut totals.cleared, size)?;
                totals.processed += 1;
            }
            "held" | "suspended" => add_bytes(&mut totals.retained, size)?,
            "canceled" | "already_missing" => totals.processed += 1,
            _ => {}
        }
    }
    Ok(totals)
}

fn add_bytes(total: &mut i64, size: i64) -> Result<()> {
    *total = total
        .checked_add(size)
        .ok_or(Error::Invalid("archive cleanup bytes overflow"))?;
    Ok(())
}

fn descriptor_size(data: &Value) -> Result<Option<i64>> {
    ["size", "logical_bytes"]
        .iter()
        .find_map(|key| data.get(key).filter(|v| !v.is_null()))
        .map(integer)
        .transpose()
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
    db: &mut PgConnection,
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
        .bind(descriptor).execute(db).await?;
    Ok(())
}

pub(super) async fn cleanup_history(
    db: &mut PgConnection,
    id: &str,
) -> Result<(Option<i64>, bool)> {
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
