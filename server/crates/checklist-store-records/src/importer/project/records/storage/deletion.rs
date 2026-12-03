use super::{Record, insert_items};
use crate::importer::{
    Error, Importer, Result,
    bundle::decimal,
    canonical,
    project::{
        opt_pg_text, pg_text,
        receipts::{Saved, optional_time, read_metadata, read_receipt},
        split,
    },
};
use futures_util::TryStreamExt;
use serde_json::{Value, json};
use sqlx::PgConnection;

impl Importer {
    pub(super) async fn project_deletion(
        &self,
        db: &mut PgConnection,
        record: &Record<'_>,
    ) -> Result<()> {
        let deletion = Deletion::read(record)?;
        let receipt = deletion.verify_receipt(db).await?;
        let first_reply = receipt.result.as_ref().map(|v| v.get("data").unwrap_or(v));
        deletion.record_round(db).await?;
        let (audit, item_count) = deletion.record_job(db, first_reply).await?;
        if first_reply.is_some_and(|reply| reply["_media_deletion_receipt"] == record.id) {
            deletion.record_graph_reply(db, audit, item_count).await?;
        }
        Ok(())
    }
}

struct Deletion<'a> {
    record: &'a Record<'a>,
    project: &'a str,
    round: &'a str,
    state: &'a str,
    principal: &'a str,
    command: &'a str,
}

impl<'a> Deletion<'a> {
    fn read(record: &'a Record<'a>) -> Result<Self> {
        let body = record.body;
        let project = record
            .project
            .ok_or(Error::Unproved("scoped media deletion"))?;
        let round = pg_text(&body["round_id"])?;
        let state = pg_text(&body["state"])?;
        if opt_pg_text(&body["task_id"])?.is_some_and(|task| task != round)
            || body["deletion"]["round_id"] != round
            || body["deletion"]["project_id"] != project
            || body["deletion"]["deleted"] != true
            || !matches!(
                state,
                "pending" | "complete" | "completed" | "canceled" | "retired"
            )
        {
            return Err(Error::Conflict("settled media deletion scope"));
        }
        let principal = pg_text(&body["parent_principal"])?;
        let command = pg_text(&body["parent_command_id"])?;
        Ok(Self {
            record,
            project,
            round,
            state,
            principal,
            command,
        })
    }

    async fn verify_receipt(&self, db: &mut PgConnection) -> Result<Saved> {
        let Self {
            record,
            project,
            round,
            principal,
            command,
            ..
        } = *self;
        let body = record.body;
        let receipt = read_receipt(db, principal, command)
            .await?
            .ok_or(Error::Unproved("media deletion command receipt"))?;
        if !receipt.committed
            || receipt.digest != pg_text(&body["intent_digest"])?
            || receipt
                .scope
                .as_deref()
                .is_some_and(|scope| scope != project)
        {
            return Err(Error::Conflict("media deletion receipt lineage"));
        }
        let first_reply = receipt.result.as_ref().map(|v| v.get("data").unwrap_or(v));
        match first_reply {
            Some(reply)
                if reply["_media_deletion_receipt"] == record.id
                    && reply["round_id"] == round
                    && reply["project_id"] == project => {}
            Some(reply)
                if reply["byte_deletion_receipt_id"] == record.id
                    && reply["round_id"] == round
                    && reply["project_id"] == project
                    && reply["files"].is_array() =>
            {
                let mut expected = body["deletion"].clone();
                if expected.get("kept_attachments").is_none() {
                    expected["kept_attachments"] = json!([]);
                }
                if !expected
                    .as_object()
                    .is_some_and(|audit| audit.iter().all(|(key, value)| reply[key] == *value))
                {
                    return Err(Error::Conflict("inline media deletion first reply"));
                }
            }
            None if receipt.state == "expired" => {
                self.verify_retired_receipt(db).await?;
            }
            _ => return Err(Error::Conflict("media deletion first reply")),
        }
        Ok(receipt)
    }

    async fn verify_retired_receipt(&self, db: &mut PgConnection) -> Result<()> {
        let Self {
            project,
            round,
            principal,
            ..
        } = *self;
        let corroborated: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM checklist.events WHERE project_id=$1
                     AND kind='media_round_deleted' AND entity_id=$2 AND actor=$3
                     AND payload=$4)",
        )
        .bind(project)
        .bind(round)
        .bind(principal)
        .bind(&self.record.body["deletion"])
        .fetch_one(&mut *db)
        .await?;
        if !corroborated {
            return Err(Error::Unproved("retired media deletion commit event"));
        }
        Ok(())
    }

    async fn record_round(&self, db: &mut PgConnection) -> Result<()> {
        let Self { project, round, .. } = *self;
        let existing: Option<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT project_id::text, family,state FROM checklist.media_records WHERE id=$1",
        )
        .bind(round)
        .fetch_optional(&mut *db)
        .await?;
        if let Some((scope, family, state)) = existing {
            if scope != project || family != "media_round" || state.as_deref() != Some("tombstone")
            {
                return Err(Error::Conflict(
                    "media deletion collides with non-tombstone round",
                ));
            }
        } else {
            sqlx::query(
                "INSERT INTO checklist.media_records (id,project_id,revision,family,state,details)
                 VALUES ($1,$2,1,'media_round','tombstone','{}')",
            )
            .bind(round)
            .bind(project)
            .execute(&mut *db)
            .await?;
        }
        Ok(())
    }

    async fn record_job(
        &self,
        db: &mut PgConnection,
        first_reply: Option<&Value>,
    ) -> Result<(Value, i64)> {
        let Self {
            record,
            project,
            round,
            state,
            principal,
            command,
        } = *self;
        let body = record.body;
        let generation = opt_pg_text(&body["descriptor_page_generation"])?;
        let (watermark, retry) = cleanup_history(db, record.id).await?;
        let mut audit = body["deletion"].clone();
        audit["byte_deletion_receipt_id"] = json!(record.id);
        audit["legacy_first_reply"] = json!(first_reply);
        audit["legacy_graph_cleanup_state"] = body["media_graph_cleanup_state"].clone();
        let item_count = if generation.is_some() {
            body["descriptor_count"]
                .as_i64()
                .ok_or(Error::Invalid("deletion descriptor count"))?
        } else {
            body["objects"]
                .as_array()
                .ok_or(Error::Invalid("inline deletion descriptors"))?
                .len() as i64
        };
        sqlx::query(
            "INSERT INTO checklist.storage_jobs (id,project_id,cause,media_round_id,descriptor_page_generation,
              storage_order,revision,kind,state,parent_principal,parent_command_id,created_at,updated_at,
              completed_at,details,legacy_backup_seen_rowid,legacy_copy_retry_consumed,item_count)
             VALUES ($1,$2,'media_round_delete',$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17)",
        ).bind(record.id).bind(project).bind(round).bind(generation).bind(record.ordinal)
            .bind(record.revision).bind(pg_text(&body["kind"])?).bind(state).bind(principal).bind(command)
            .bind(optional_time(&body["created_at"])?).bind(optional_time(&body["updated_at"])?)
            .bind(optional_time(&body["completed_at"])?).bind(&audit).bind(watermark).bind(retry).bind(item_count)
            .execute(&mut *db).await?;
        if let Some(generation) = generation {
            deletion_pages(db, record.id, project, generation, body).await?;
        } else {
            let initial = first_reply
                .and_then(|reply| reply.get("files"))
                .unwrap_or(&Value::Null);
            deletion_items(db, record.id, 0, &body["objects"], initial).await?;
        }
        kept_pages(db, record.id, &body["deletion"]).await?;
        Ok((audit, item_count))
    }

    async fn record_graph_reply(
        &self,
        db: &mut PgConnection,
        audit: Value,
        item_count: i64,
    ) -> Result<()> {
        let Self {
            record,
            project,
            principal,
            command,
            ..
        } = *self;
        let body = record.body;
        let mut reply = audit;
        let header = reply
            .as_object_mut()
            .ok_or(Error::Invalid("deletion audit"))?;
        for key in [
            "legacy_first_reply",
            "legacy_graph_cleanup_state",
            "kept_attachment_count",
        ] {
            header.remove(key);
        }
        reply["cleanup_state"] = body["media_graph_cleanup_state"].clone();
        let mut encoded_bytes = canonical(&reply)?.len();
        let files = reply_items(db, record.id, "initial_files", &mut encoded_bytes).await?;
        if files.len() as i64 != item_count {
            return Err(Error::Conflict("ordered graph deletion first reply"));
        }
        reply["files"] = json!(files);
        reply["kept_attachments"] =
            json!(reply_items(db, record.id, "kept_attachments", &mut encoded_bytes).await?);
        // Graph pages retain the exact first outcome. Store that immutable
        // result through the ordinary command replay and payload expiry path.
        let (inline, payload) = split(db, &reply).await?;
        let updated = sqlx::query(
                "UPDATE checklist.commands SET method='media_round_delete',project_id=$3,result=$4,payload_id=$5
                 WHERE principal=$1 AND command_id=$2 AND state='succeeded'",
            ).bind(principal).bind(command).bind(project).bind(inline).bind(payload)
                .execute(&mut *db).await?;
        if updated.rows_affected() != 1 {
            return Err(Error::Conflict("media deletion replay receipt"));
        }
        Ok(())
    }
}

async fn reply_items(
    db: &mut PgConnection,
    job: &str,
    section: &str,
    encoded_bytes: &mut usize,
) -> Result<Vec<Value>> {
    let mut source = sqlx::query_scalar::<_, Value>(
        "SELECT descriptor FROM checklist.storage_job_items
         WHERE job_id=$1 AND section=$2 ORDER BY ordinal",
    )
    .bind(job)
    .bind(section)
    .fetch(db);
    let mut items = Vec::new();
    while let Some(item) = source.try_next().await? {
        *encoded_bytes += canonical(&item)?.len() + usize::from(!items.is_empty());
        if *encoded_bytes > 16 * 1024 * 1024 {
            return Err(Error::Unproved(
                "legacy graph reply needs paged command replay",
            ));
        }
        items.push(item);
    }
    Ok(items)
}

async fn cleanup_history(db: &mut PgConnection, id: &str) -> Result<(Option<i64>, bool)> {
    let seen = read_metadata(
        db,
        "ticket-cleanup-backup-seen",
        &format!("ticket-cleanup-backup-seen:{id}"),
    )
    .await?
    .map(|value| decimal(value.as_str().unwrap_or("")))
    .transpose()?;
    let retry = read_metadata(
        db,
        "ticket-cleanup-copy-retry-seen",
        &format!("ticket-cleanup-copy-retry-seen:{id}"),
    )
    .await?
    .is_some_and(|value| value == true);
    Ok((seen, retry))
}

async fn deletion_pages(
    db: &mut PgConnection,
    job: &str,
    project: &str,
    generation: &str,
    parent: &Value,
) -> Result<()> {
    let prefix = pg_text(&parent["descriptor_page_prefix"])?;
    let expected = parent["descriptor_count"]
        .as_i64()
        .ok_or(Error::Invalid("deletion descriptor count"))?;
    if parent["objects"].as_array().is_none_or(|v| !v.is_empty()) {
        return Err(Error::Conflict("paged deletion also claims inline objects"));
    }
    let mut offset = 0i64;
    while offset < expected {
        let id = format!("{prefix}{offset:016x}");
        let identity = canonical(&("records", [&id]))?;
        let raw: Vec<u8> = sqlx::query_scalar(
            "SELECT line FROM checklist.move_import_rows
             WHERE part='records/records--storage_job.ndjson' AND identity=$1",
        )
        .bind(identity)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::Unproved("missing deletion descriptor page"))?;
        let line: crate::importer::bundle::Line = crate::importer::parse(&raw)?;
        let page = Record::new(&line)?;
        let body = page.body;
        if page.project != Some(project)
            || body["cause"] != "descriptor_page"
            || body["page_parent"] != job
            || body["page_generation"] != generation
            || body["page_offset"].as_i64() != Some(offset)
        {
            return Err(Error::Conflict(
                "descriptor page scope, offset or generation",
            ));
        }
        let count = deletion_items(
            db,
            job,
            offset,
            &body["objects"],
            &body["media_initial_files"],
        )
        .await?;
        if count == 0 {
            return Err(Error::Conflict("empty deletion descriptor page"));
        }
        let (watermark, retry) = cleanup_history(db, &id).await?;
        sqlx::query(
            "INSERT INTO checklist.storage_job_descriptor_pages
             (project_id,job_id,page_id,page_generation,first_item,item_count,
              legacy_backup_seen_rowid,legacy_copy_retry_consumed) VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
        ).bind(project).bind(job).bind(&id).bind(generation).bind(offset)
            .bind(i32::try_from(count).map_err(|_| Error::Invalid("descriptor page size"))?)
            .bind(watermark).bind(retry).execute(&mut *db).await?;
        offset += count;
    }
    if offset != expected {
        return Err(Error::Conflict("deletion descriptor count"));
    }
    Ok(())
}

async fn deletion_items(
    db: &mut PgConnection,
    job: &str,
    offset: i64,
    objects: &Value,
    initial: &Value,
) -> Result<i64> {
    let objects = objects
        .as_array()
        .ok_or(Error::Invalid("ordered deletion descriptors"))?;
    let initial = initial.as_array();
    if initial.is_some_and(|rows| rows.len() != objects.len()) {
        return Err(Error::Conflict(
            "descriptor page and ordered first reply count",
        ));
    }
    for (index, original) in objects.iter().enumerate() {
        if !original.is_object() {
            return Err(Error::Invalid("deletion descriptor"));
        }
        let initial = initial.and_then(|rows| rows.get(index));
        if let Some(first) = initial
            && (first["representation"] != original["representation"]
                || first["relative_path"] != original["relative_path"])
        {
            return Err(Error::Conflict(
                "ordered initial and active deletion descriptor",
            ));
        }
        let state = match original["state"].as_str() {
            Some("removed" | "moved" | "trashed") => "moved",
            Some("retained" | "kept") => "retained",
            _ => "held",
        };
        sqlx::query(
            "INSERT INTO checklist.storage_job_items (job_id,section,ordinal,state,reason,descriptor)
             VALUES ($1,'files',$2,$3,$4,$5)",
        ).bind(job).bind(offset + index as i64).bind(state)
            .bind(original["reason"].as_str()).bind(original).execute(&mut *db).await?;
    }
    if let Some(initial) = initial {
        insert_items(db, job, "initial_files", offset, &json!(initial)).await?;
    }
    Ok(objects.len() as i64)
}

async fn kept_pages(db: &mut PgConnection, job: &str, audit: &Value) -> Result<()> {
    let first_count = if audit["kept_attachments"].is_array() {
        insert_items(db, job, "kept_attachments", 0, &audit["kept_attachments"]).await?
    } else {
        0
    };
    let expected = audit["kept_attachment_count"]
        .as_i64()
        .unwrap_or(first_count);
    let mut count = first_count;
    while count < expected {
        let key = format!("media-round-deletion-kept:{job}:{count:08}");
        let values = read_metadata(db, "media-round-deletion-kept", &key)
            .await?
            .ok_or(Error::Unproved(
                "missing ordered kept-attachment audit page",
            ))?;
        let added = insert_items(db, job, "kept_attachments", count, &values).await?;
        if added == 0 {
            return Err(Error::Conflict("empty kept-attachment audit page"));
        }
        count += added;
    }
    if count != expected {
        return Err(Error::Conflict("kept-attachment audit count"));
    }
    Ok(())
}
