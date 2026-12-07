use super::{
    Record,
    jobs::{Job, insert_item, insert_items},
    pages::DescriptorPages,
};
use crate::importer::project::sql_json;
use crate::importer::project::target::{ReadScalar as _, Target, WriteQuery as _};
use crate::importer::{
    Error, Result,
    project::{
        opt_pg_text, pg_text,
        receipts::{Saved, read_metadata, read_receipt},
        split,
    },
};
use checklist_move_json as wire;
use futures_util::TryStreamExt;
use serde_json::{Value, json};

pub(super) async fn project_deletion(db: &mut Target<'_>, record: &Record<'_>) -> Result<()> {
    let deletion = Deletion::read(record)?;
    let receipt = deletion.verify_receipt(db).await?;
    let first_reply = receipt.result.as_ref().map(|v| v.get("data").unwrap_or(v));
    let replay = first_reply.is_some_and(|reply| reply["_media_deletion_receipt"] == record.id);
    if replay {
        db.capture_replay();
    }
    deletion.record_round(db).await?;
    let (audit, item_count) = deletion.record_job(db, first_reply).await?;
    if replay {
        deletion.record_graph_reply(db, audit, item_count).await?;
    }
    Ok(())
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

    async fn verify_receipt(&self, db: &mut Target<'_>) -> Result<Saved> {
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
                if !inline_audit_matches(reply, &body["deletion"])? {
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

    async fn verify_retired_receipt(&self, db: &mut Target<'_>) -> Result<()> {
        let Self {
            project,
            round,
            principal,
            ..
        } = *self;
        let corroborated: bool = sqlx::query_scalar(include_str!(
            "statements/verify_retired_receipt_select_events.sql"
        ))
        .bind(project)
        .bind(round)
        .bind(principal)
        .bind(sql_json(&self.record.body["deletion"]))
        .read_one(db, true)
        .await?;
        if !corroborated {
            return Err(Error::Unproved("retired media deletion commit event"));
        }
        Ok(())
    }

    async fn record_round(&self, db: &mut Target<'_>) -> Result<()> {
        let Self { project, round, .. } = *self;
        let existing = if let Some(live) = db.live() {
            sqlx::query_as::<_, (String, String, Option<String>)>(
                "SELECT project_id::text, family,state FROM checklist.media_records WHERE id=$1",
            )
            .bind(round)
            .fetch_optional(live)
            .await?
        } else {
            None
        };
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
            .write(db)
            .await?;
        }
        Ok(())
    }

    async fn record_job(
        &self,
        db: &mut Target<'_>,
        first_reply: Option<&Value>,
    ) -> Result<(Value, i64)> {
        let Self {
            record,
            round,
            state,
            ..
        } = *self;
        let body = record.body;
        let pages = DescriptorPages::from_record(record)?;
        let mut audit = body["deletion"].clone();
        audit["byte_deletion_receipt_id"] = json!(record.id);
        audit["legacy_first_reply"] = json!(first_reply);
        audit["legacy_graph_cleanup_state"] = body["media_graph_cleanup_state"].clone();
        let item_count = if let Some(pages) = &pages {
            pages.count
        } else {
            body["objects"]
                .as_array()
                .ok_or(Error::Invalid("inline deletion descriptors"))?
                .len() as i64
        };
        Job {
            kind: pg_text(&body["kind"])?,
            state,
            ticket: None,
            round: Some(round),
            generation: pages.as_ref().map(|pages| pages.generation),
            item_count: Some(item_count),
            archive: None,
        }
        .insert(db, record, &audit)
        .await?;
        if let Some(pages) = pages {
            pages.project(db, true).await?;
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
        db: &mut Target<'_>,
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
        let mut encoded_bytes = wire::payload(&reply).map_err(Error::Invalid)?.len();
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
                .write(db).await?;
        if updated != 1 {
            return Err(Error::Conflict("media deletion replay receipt"));
        }
        Ok(())
    }
}

fn inline_audit_matches(reply: &Value, audit: &Value) -> Result<bool> {
    let kept = reply.get("kept_attachments");
    let admissible = match audit.get("kept_attachments") {
        None => kept.is_none_or(|value| value.as_array().is_some_and(Vec::is_empty)),
        Some(Value::Array(_)) => kept.is_some_and(Value::is_array),
        _ => false,
    };
    Ok(admissible && wire::has_payload_fields(reply, audit)?)
}

async fn reply_items(
    db: &mut Target<'_>,
    job: &str,
    section: &str,
    encoded_bytes: &mut usize,
) -> Result<Vec<Value>> {
    if let Target::Dry(_, Some(replay)) = db {
        let items = if section == "initial_files" {
            &mut replay.initial_files
        } else {
            &mut replay.kept_attachments
        };
        let mut checked = Vec::new();
        for item in std::mem::take(items) {
            append_item(&mut checked, encoded_bytes, item)?;
        }
        return Ok(checked);
    }
    let live = db.live().ok_or(Error::Invalid("missing dry-run replay"))?;
    let mut source = sqlx::query_scalar::<_, String>(
        "SELECT descriptor::text FROM checklist.storage_job_items
         WHERE job_id=$1 AND section=$2 ORDER BY ordinal",
    )
    .bind(job)
    .bind(section)
    .fetch(live);
    let mut items = Vec::new();
    while let Some(item) = source.try_next().await? {
        let item = wire::decode_value(&item).map_err(Error::Invalid)?;
        append_item(&mut items, encoded_bytes, item)?;
    }
    Ok(items)
}

fn append_item(items: &mut Vec<Value>, encoded_bytes: &mut usize, item: Value) -> Result<()> {
    *encoded_bytes +=
        wire::payload(&item).map_err(Error::Invalid)?.len() + usize::from(!items.is_empty());
    if *encoded_bytes > wire::limits::get("logical_payload_bytes") {
        return Err(Error::Unproved(
            "legacy graph reply needs paged command replay",
        ));
    }
    items.push(item);
    Ok(())
}

pub(super) async fn deletion_items(
    db: &mut Target<'_>,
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
        insert_item(
            db,
            job,
            "files",
            offset + index as i64,
            Some(state),
            original,
        )
        .await?;
    }
    if let Some(initial) = initial {
        insert_items(db, job, "initial_files", offset, &json!(initial)).await?;
    }
    Ok(objects.len() as i64)
}

async fn kept_pages(db: &mut Target<'_>, job: &str, audit: &Value) -> Result<()> {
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

#[cfg(test)]
mod tests {
    use super::{inline_audit_matches, json};

    #[test]
    fn historical_inline_kept_attachment_audit() {
        let omitted = json!({"counts":{"items":2}});
        let empty = json!({"counts":{"items":2},"kept_attachments":[]});
        let explicit = json!({"counts":{"items":2},"kept_attachments":[{"attachment_id":"a"}]});
        let different = json!({"counts":{"items":2},"kept_attachments":[{"attachment_id":"b"}]});
        let null = json!({"counts":{"items":2},"kept_attachments":null});
        let changed_counts = json!({"counts":{"items":3}});

        for (audit, reply) in [
            (&omitted, &omitted),
            (&omitted, &empty),
            (&explicit, &explicit),
        ] {
            assert!(inline_audit_matches(reply, audit).unwrap());
        }
        for (audit, reply) in [
            (&empty, &omitted),
            (&omitted, &explicit),
            (&omitted, &null),
            (&null, &null),
            (&explicit, &different),
            (&omitted, &changed_counts),
        ] {
            assert!(!inline_audit_matches(reply, audit).unwrap());
        }
    }
}
