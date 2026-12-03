use super::{Record, optional_time};
use crate::importer::{
    Error, Importer, Result,
    bundle::{Managed, decimal},
    canonical, digest, digest_text,
    project::{
        Page, epic_proof, opt_pg_text, pg_text,
        receipts::{read_metadata, read_receipt},
    },
};
use futures_util::TryStreamExt;
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Transaction};
use uuid::Uuid;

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

    pub(in crate::importer::project) async fn prepare_managed_references(&self) -> Result<()> {
        for entry in &self.bundle.managed {
            if entry.state != "captured" || entry.source.family == "metadata" {
                continue;
            }
            let (_, key, _, _) = self.reference_destination(entry)?;
            let blob = entry
                .locator
                .as_ref()
                .and_then(|key| self.bundle.files.get(key))
                .ok_or(Error::Invalid("managed object locator"))?;
            self.ensure_object(blob, &key).await?;
        }
        Ok(())
    }

    fn reference_destination<'a>(
        &self,
        entry: &'a Managed,
    ) -> Result<(Uuid, String, &'static str, &'a str)> {
        let reference = &entry.source;
        let project = reference
            .project_id
            .as_deref()
            .ok_or(Error::Unproved("object project"))?;
        let ticket = reference.ticket_id.as_deref();
        let representation = reference.representation.as_str();
        let (kind, name) = match reference.family.as_str() {
            "attachment" => ("attachment", representation),
            "project" => ("project_icon", "icon"),
            "source_execution" => ("source_execution", "output"),
            "source_capture" => ("source_capture", "file"),
            "manifest" => ("source_capture", "manifest-file"),
            _ => {
                return Err(Error::Unproved(
                    "captured managed family needs a destination object mapping",
                ));
            }
        };
        let digest = digest(&canonical(&(
            "checklist-move-attachment-v1",
            self.destination.incarnation,
            reference,
        ))?);
        let object = Uuid::from_bytes(digest[..16].try_into().expect("UUID length"));
        let key = if let Some(ticket) = ticket {
            format!("projects/{project}/tickets/{ticket}/{kind}/{object}/v1/{name}")
        } else {
            format!("projects/{project}/shared/{kind}/{object}/v1/{name}")
        };
        Ok((object, key, kind, name))
    }

    async fn project_reference(&self, db: &mut PgConnection, entry: &Managed) -> Result<()> {
        let reference = &entry.source;
        if entry.state != "captured" {
            if reference.family == "attachment"
                && matches!(
                    entry.state.as_str(),
                    "settled_missing" | "cleaned" | "excluded"
                )
                && matches!(reference.representation.as_str(), "" | "original")
            {
                sqlx::query(
                    "UPDATE checklist.attachments SET availability=$3
                    WHERE id=$1 AND project_id=$2 AND mode='managed' AND availability='available'",
                )
                .bind(&reference.source_ref)
                .bind(reference.project_id.as_deref())
                .bind(if entry.state == "cleaned" {
                    "cleaned"
                } else {
                    "unavailable"
                })
                .execute(db)
                .await?;
            }
            return Ok(());
        }
        let sha256 = digest_text(
            entry
                .sha256
                .as_deref()
                .ok_or(Error::Invalid("managed object digest"))?,
        )?;
        let size = decimal(
            entry
                .bytes
                .as_deref()
                .ok_or(Error::Invalid("managed object size"))?,
        )?;
        let id = &reference.source_ref;
        if reference.family == "metadata" {
            let historical =
                read_metadata(db, "backup-historical-catalog", &reference.source_ref).await?;
            if reference.representation != "historical_catalog" || historical.is_none() {
                return Err(Error::Unproved("historical backup catalog"));
            }
            return Ok(());
        }
        let project = reference
            .project_id
            .as_deref()
            .ok_or(Error::Unproved("object project"))?;
        let ticket = reference.ticket_id.as_deref();
        let representation = reference.representation.as_str();
        let revision = verify_reference(db, entry, size).await?;
        let (object, key, kind, name) = self.reference_destination(entry)?;
        let verified: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM checklist.move_import_objects
             WHERE object_key=$1 AND digest=$2 AND bytes=$3 AND verified)",
        )
        .bind(&key)
        .bind(&sha256[..])
        .bind(size)
        .fetch_one(&mut *db)
        .await?;
        if !verified {
            return Err(Error::Unproved("verified final object journal entry"));
        }
        sqlx::query(
            "WITH imported AS (
               INSERT INTO checklist.objects (id,object_series_id,project_id,ticket_id,kind,revision,
                 object_version,bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
               VALUES ($1,$1,$2,$3,$12,$4,1,$5,$6,$13,$8,$9,'available',$10,$10)
               RETURNING id
             ) INSERT INTO checklist.object_references (object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
               SELECT imported.id,$14,$11,$7,$2,$3,true FROM imported",
        ).bind(object).bind(project).bind(ticket).bind(revision).bind(self.objects.exact.bucket())
            .bind(&key).bind(representation).bind(size).bind(&sha256[..]).bind(self.bundle.captured_at)
            .bind(id).bind(kind).bind(name).bind(&reference.family).execute(db).await?;
        Ok(())
    }

    async fn project_deletion(&self, db: &mut PgConnection, record: &Record<'_>) -> Result<()> {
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
                let corroborated: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT FROM checklist.events WHERE project_id=$1
                     AND kind='media_round_deleted' AND entity_id=$2 AND actor=$3
                     AND payload=$4)",
                )
                .bind(project)
                .bind(round)
                .bind(principal)
                .bind(&body["deletion"])
                .fetch_one(&mut *db)
                .await?;
                if !corroborated {
                    return Err(Error::Unproved("retired media deletion commit event"));
                }
            }
            _ => return Err(Error::Conflict("media deletion first reply")),
        }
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
        if first_reply.is_some_and(|reply| reply["_media_deletion_receipt"] == record.id) {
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
            let (inline, payload) = super::split(db, &reply).await?;
            let updated = sqlx::query(
                "UPDATE checklist.commands SET method='media_round_delete',project_id=$3,result=$4,payload_id=$5
                 WHERE principal=$1 AND command_id=$2 AND state='succeeded'",
            ).bind(principal).bind(command).bind(project).bind(inline).bind(payload)
                .execute(&mut *db).await?;
            if updated.rows_affected() != 1 {
                return Err(Error::Conflict("media deletion replay receipt"));
            }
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

async fn verify_reference(db: &mut PgConnection, entry: &Managed, size: i64) -> Result<i64> {
    let source = &entry.source;
    let sha = entry.sha256.as_deref();
    let line: Vec<u8> = sqlx::query_scalar(
        "SELECT line FROM checklist.move_import_rows WHERE part=$1 AND identity=$2",
    )
    .bind(format!("records/records--{}.ndjson", source.family))
    .bind(canonical(&("records", [&source.source_ref]))?)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unproved("managed representation source"))?;
    let line: crate::importer::bundle::Line = crate::importer::parse(&line)?;
    let record = Record::new(&line)?;
    let body = record.body;
    if record.project != source.project_id.as_deref()
        || body["task_id"].as_str() != source.ticket_id.as_deref()
    {
        return Err(Error::Conflict("managed representation scope"));
    }
    let name = source.representation.as_str();
    let regular = entry.kind.as_deref() == Some("file");
    let matches = match (source.family.as_str(), name) {
        ("attachment", "original") => {
            regular
                && body["mode"] == "managed"
                && body["sha256"].as_str() == sha
                && body["size"].as_i64() == Some(size)
        }
        ("attachment", "preview" | "display") => regular && body["mode"] == "managed",
        ("project", "icon") => regular && body["icon_asset"]["sha256"].as_str() == sha,
        ("source_execution", "output") => regular && body["output_sha256"].as_str() == sha,
        ("manifest" | "source_capture", path) => {
            let snapshot = if source.family == "manifest" {
                &body["evidence"]["source_capture"]
            } else {
                body
            };
            let capture_id = pg_text(&snapshot["id"])?;
            let entry_path = path
                .strip_prefix(capture_id)
                .and_then(|p| p.strip_prefix(':'))
                .ok_or(Error::Unproved("captured file identity"))?;
            snapshot["files"].as_array().is_some_and(|files| {
                files.iter().any(|file| {
                    file["path"] == entry_path
                        && file["kind"].as_str() == entry.kind.as_deref()
                        && file["sha256"].as_str() == sha
                        && file["size"].as_i64().is_none_or(|n| n == size)
                })
            })
        }
        _ => false,
    };
    if !matches {
        return Err(Error::Conflict("managed representation field or digest"));
    }
    Ok(record.revision)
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
