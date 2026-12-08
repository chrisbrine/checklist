use super::Record;
use super::media_links::lookup;
use crate::importer::{
    BATCH_ROWS, Error, Importer, Result,
    bundle::{Blob, Line, Managed, decimal, integer},
    canonical, digest, digest_text,
    measurements::observe,
    objects::{ObjectBatch, ObjectPhase},
    project::{
        pg_text,
        receipts::read_metadata,
        target::{Target, WriteQuery as _},
    },
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::time::Instant;
use uuid::Uuid;

impl Importer {
    pub(in crate::importer::project) async fn prepare_managed_references(&self) -> Result<()> {
        let started = Instant::now();
        let mut batch = ObjectBatch::new(ObjectPhase::Final);
        for entry in self.bundle.managed()? {
            if let Some((blob, key)) = self.final_object(&entry?).await? {
                self.push_object(&mut batch, blob, key).await?;
            }
        }
        self.finish_objects(&mut batch).await?;
        observe(|stats| stats.final_objects += started.elapsed());
        Ok(())
    }

    /// Check every managed inventory entry and write mapped objects in batches.
    pub(super) async fn project_references(&self, db: &mut PgConnection) -> Result<()> {
        let (bucket, captured) = (self.objects.exact.bucket(), self.bundle.captured_at);
        let (db, last, mut rows) = (
            &mut Target::Live(db),
            &mut LastSource::default(),
            Vec::new(),
        );
        for entry in self.bundle.managed()? {
            let row = reference_row(db, &entry?, self.destination.incarnation, last).await?;
            rows.extend(row);
            if rows.len() == BATCH_ROWS {
                insert_rows(db, &std::mem::take(&mut rows), bucket, captured).await?;
            }
        }
        insert_rows(db, &rows, bucket, captured).await
    }

    async fn final_object(&self, entry: &Managed) -> Result<Option<(&Blob, String)>> {
        if entry.state != "captured" || entry.staging_only() {
            return Ok(None);
        }
        if let Some(field) = source_state_field(entry)
            && !maps_source_state(
                &mut Target::Live(&mut *self.pool.acquire().await?),
                entry,
                field,
                &mut LastSource::default(),
            )
            .await?
        {
            return Ok(None);
        }
        let (_, key, _, _) = reference_destination(entry, self.destination.incarnation)?;
        let blob = entry
            .locator
            .as_ref()
            .and_then(|key| self.bundle.files.get(key))
            .ok_or(Error::Invalid("managed object locator"))?;
        Ok(Some((blob, key)))
    }
}

fn reference_destination(
    entry: &Managed,
    incarnation: Uuid,
) -> Result<(Uuid, String, &'static str, &str)> {
    let reference = &entry.source;
    let project = reference
        .project_id
        .as_deref()
        .ok_or(Error::Unproved("object project"))?;
    let ticket = reference.ticket_id.as_deref();
    let representation = reference.representation.as_str();
    let (kind, name) = match reference.family.as_str() {
        "attachment" if matches!(representation, "original" | "preview") => {
            ("attachment", representation)
        }
        "project" => ("project_icon", "icon"),
        "source_execution" => ("source_execution", "output"),
        "source_capture" => ("source_capture", "file"),
        "manifest" => ("source_capture", "manifest-file"),
        "storage_job" if representation == "final:original" => ("attachment", "original"),
        _ => {
            return Err(Error::Unproved(
                "captured managed family needs a destination object mapping",
            ));
        }
    };
    let digest = digest(&canonical(&(
        "checklist-move-attachment-v1",
        incarnation,
        reference,
    ))?);
    let object = Uuid::from_bytes(digest[..16].try_into().expect("UUID length"));
    let key = if let Some(ticket) = ticket {
        format!("projects/{project}/tickets/{ticket}/{kind}/{object}/v1/{name}")
    } else {
        format!("projects/{project}/shared/{kind}/{object}/v1/{name}")
    };
    if key.len() > checklist_move_json::limits::get("object_key_bytes") {
        return Err(Error::Invalid("mapped object key exceeds the target limit"));
    }
    Ok((object, key, kind, name))
}

/// Check one managed inventory entry. A captured entry that maps to a
/// destination object returns its object and reference row.
pub(super) async fn reference_row(
    db: &mut Target<'_>,
    entry: &Managed,
    incarnation: Uuid,
    last: &mut LastSource,
) -> Result<Option<Value>> {
    let reference = &entry.source;
    if entry.state != "captured" {
        project_unavailable_reference(db, entry).await?;
        return Ok(None);
    }
    if reference.family == "metadata" {
        verify_historical_catalog(db, entry).await?;
        return Ok(None);
    }
    if !maps_object(db, entry, last).await? {
        return Ok(None);
    }
    let (sha256, size) = reference_bytes(entry)?;
    let project = reference
        .project_id
        .as_deref()
        .ok_or(Error::Unproved("object project"))?;
    let revision = verify_reference(db, entry, size, last).await?;
    let (object, key, kind, name) = reference_destination(entry, incarnation)?;
    Ok(Some(json!({
        "object": object.to_string(), "project": project, "ticket": reference.ticket_id,
        "revision": revision, "key": key, "representation": reference.representation,
        "size": size, "sha256": crate::importer::hex(&sha256), "id": reference.source_ref,
        "kind": kind, "name": name, "family": reference.family,
    })))
}

/// Write checked rows with one statement. Each object needs its verified final
/// journal entry with the same digest and length.
pub(super) async fn insert_rows(
    db: &mut Target<'_>,
    rows: &[Value],
    bucket: &str,
    captured: time::OffsetDateTime,
) -> Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let written = sqlx::query(include_str!(
        "statements/project_reference_with_objects.sql"
    ))
    .bind(sqlx::types::Json(rows))
    .bind(bucket)
    .bind(captured)
    .write(db)
    .await?;
    if written != rows.len() as u64 {
        return Err(Error::Unproved("verified final object journal entry"));
    }
    Ok(())
}

/// The last managed source record. The inventory lists the files of one
/// record next to each other, so most entries reuse it.
#[derive(Default)]
pub(super) struct LastSource(Option<(String, String, Line)>);

impl LastSource {
    async fn line(&mut self, db: &mut Target<'_>, entry: &Managed) -> Result<&Line> {
        let source = &entry.source;
        if !matches!(&self.0, Some((family, id, _)) if *family == source.family && *id == source.source_ref)
        {
            let line = lookup(db, &source.family, &source.source_ref)
                .await?
                .ok_or(Error::Unproved("managed representation source"))?;
            self.0 = Some((source.family.clone(), source.source_ref.clone(), line));
        }
        Ok(&self.0.as_ref().expect("cached managed source").2)
    }
}

fn reference_bytes(entry: &Managed) -> Result<(crate::importer::Digest, i64)> {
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
    Ok((sha256, size))
}

async fn verify_historical_catalog(db: &mut Target<'_>, entry: &Managed) -> Result<()> {
    let source = &entry.source;
    let historical = read_metadata(db, "backup-historical-catalog", &source.source_ref)
        .await?
        .ok_or(Error::Unproved("historical backup catalog"))?;
    let size = integer(&historical["size"])?.to_string();
    if source.representation != "historical_catalog"
        || source.project_id.is_some()
        || entry.kind.as_deref() != Some("file")
        || historical["sha256"].as_str() != entry.sha256.as_deref()
        || Some(size.as_str()) != entry.bytes.as_deref()
    {
        return Err(Error::Unproved("historical backup catalog"));
    }
    Ok(())
}

async fn project_unavailable_reference(db: &mut Target<'_>, entry: &Managed) -> Result<()> {
    let reference = &entry.source;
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
        .write(db)
        .await?;
    }
    Ok(())
}

async fn maps_object(db: &mut Target<'_>, entry: &Managed, last: &mut LastSource) -> Result<bool> {
    if entry.staging_only() {
        return Ok(false);
    }
    match source_state_field(entry) {
        Some(field) => maps_source_state(db, entry, field, last).await,
        None => Ok(true),
    }
}

fn source_state_field(entry: &Managed) -> Option<&'static str> {
    match (
        entry.source.family.as_str(),
        entry.source.representation.as_str(),
    ) {
        ("attachment", "original") => Some("availability"),
        ("storage_job", "final:original") => Some("state"),
        _ => None,
    }
}

async fn maps_source_state(
    db: &mut Target<'_>,
    entry: &Managed,
    field: &str,
    last: &mut LastSource,
) -> Result<bool> {
    let record = Record::new(last.line(db, entry).await?)?;
    match (field, record.body[field].as_str()) {
        ("availability", Some("available")) | ("state", Some("finalized")) => Ok(true),
        ("availability", Some("original_cleanup_pending" | "original_missing"))
        | ("state", Some("reserved" | "staging")) => Ok(false),
        _ => Err(Error::Unproved("captured original storage state")),
    }
}

async fn verify_reference(
    db: &mut Target<'_>,
    entry: &Managed,
    size: i64,
    last: &mut LastSource,
) -> Result<i64> {
    let source = &entry.source;
    let sha = entry.sha256.as_deref();
    let record = Record::new(last.line(db, entry).await?)?;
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
                && body["availability"] == "available"
                && body["sha256"].as_str() == sha
                && body["size"].as_i64() == Some(size)
        }
        ("attachment", "preview") => {
            regular && body["mode"] == "managed" && body["preview_path"].is_string()
        }
        ("project", "icon") => regular && body["icon_asset"]["sha256"].as_str() == sha,
        ("source_execution", "output") => regular && body["output_sha256"].as_str() == sha,
        ("storage_job", "final:original") => regular && finalized_original(body, sha, size)?,
        ("manifest", path) => {
            verify_capture_file(&body["evidence"]["source_capture"], entry, size, path)?
        }
        ("source_capture", path) => verify_capture_file(body, entry, size, path)?,
        _ => false,
    };
    if !matches {
        return Err(Error::Conflict("managed representation field or digest"));
    }
    Ok(record.revision)
}

fn verify_capture_file(
    snapshot: &serde_json::Value,
    entry: &Managed,
    size: i64,
    path: &str,
) -> Result<bool> {
    let capture_id = pg_text(&snapshot["id"])?;
    let entry_path = path
        .strip_prefix(capture_id)
        .and_then(|p| p.strip_prefix(':'))
        .ok_or(Error::Unproved("captured file identity"))?;
    let Some(files) = snapshot["files"].as_array() else {
        return Ok(false);
    };
    Ok(files.iter().any(|file| {
        file["path"] == entry_path
            && file["kind"].as_str() == entry.kind.as_deref()
            && file["sha256"].as_str() == entry.sha256.as_deref()
            && file["size"].as_i64().is_none_or(|n| n == size)
    }))
}

fn finalized_original(body: &serde_json::Value, sha: Option<&str>, size: i64) -> Result<bool> {
    if body["kind"] != "attachment_import"
        || body["state"] != "finalized"
        || !body["attachment_owner_id"].is_null()
    {
        return Ok(false);
    }
    let Some(objects) = body["objects"].as_array() else {
        return Ok(false);
    };
    let mut originals = objects
        .iter()
        .filter(|item| item["representation"] == "original");
    let Some(original) = originals.next() else {
        return Ok(false);
    };
    Ok(originals.next().is_none()
        && original["sha256"].as_str() == sha
        && integer(&original["size"])? == size)
}

#[cfg(test)]
mod tests {
    use super::finalized_original;
    use serde_json::json;

    #[test]
    fn finalized_import_requires_an_exact_unowned_original() {
        let dig = "a".repeat(64);
        let size = 9_007_199_254_740_993i64;
        let mut body = json!({
            "kind": "attachment_import", "state": "finalized",
            "objects": [{"representation": "original", "sha256": dig, "size": size.to_string()}],
        });
        assert!(finalized_original(&body, Some(&dig), size).unwrap());
        assert!(!finalized_original(&body, Some(&dig), size - 1).unwrap());
        assert!(!finalized_original(&body, Some("wrong"), size).unwrap());
        body["attachment_owner_id"] = json!("already-bound");
        assert!(!finalized_original(&body, Some(&dig), size).unwrap());
        body["attachment_owner_id"] = json!(null);
        let mut two = body["objects"].as_array().unwrap().clone();
        two.push(two[0].clone());
        body["objects"] = json!(two);
        assert!(!finalized_original(&body, Some(&dig), size).unwrap());
    }
}
