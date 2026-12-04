use super::Record;
use crate::importer::{
    Error, Importer, Result,
    bundle::{Managed, decimal, integer},
    canonical, digest, digest_text,
    measurements::observe,
    project::{pg_text, read_projected_line, receipts::read_metadata},
};
use sqlx::PgConnection;
use std::time::Instant;
use uuid::Uuid;

impl Importer {
    pub(in crate::importer::project) async fn prepare_managed_references(&self) -> Result<()> {
        let started = Instant::now();
        for entry in &self.bundle.managed {
            if entry.state != "captured" || entry.staging_only() {
                continue;
            }
            let maps = match source_state_field(entry) {
                Some(field) => {
                    maps_source_state(&mut *self.pool.acquire().await?, entry, field).await?
                }
                None => true,
            };
            if !maps {
                continue;
            }
            let (_, key, _, _) = self.reference_destination(entry)?;
            let blob = entry
                .locator
                .as_ref()
                .and_then(|key| self.bundle.files.get(key))
                .ok_or(Error::Invalid("managed object locator"))?;
            self.ensure_object(blob, &key, crate::importer::objects::ObjectPhase::Final)
                .await?;
        }
        observe(|stats| stats.final_objects += started.elapsed());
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

    pub(super) async fn project_reference(
        &self,
        db: &mut PgConnection,
        entry: &Managed,
    ) -> Result<()> {
        let reference = &entry.source;
        if entry.state != "captured" {
            return project_unavailable_reference(db, entry).await;
        }
        if reference.family == "metadata" {
            return verify_historical_catalog(db, entry).await;
        }
        if !maps_object(db, entry).await? {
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
             ) INSERT INTO checklist.object_references
                 (object_id,ref_kind,ref_id,representation,project_id,ticket_id,active,linked_at)
               SELECT imported.id,$14,$11,$7,$2,$3,true,$10 FROM imported",
        ).bind(object).bind(project).bind(ticket).bind(revision).bind(self.objects.exact.bucket())
            .bind(&key).bind(representation).bind(size).bind(&sha256[..]).bind(self.bundle.captured_at)
            .bind(id).bind(kind).bind(name).bind(&reference.family).execute(db).await?;
        Ok(())
    }
}

async fn verify_historical_catalog(db: &mut PgConnection, entry: &Managed) -> Result<()> {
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

async fn project_unavailable_reference(db: &mut PgConnection, entry: &Managed) -> Result<()> {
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
        .execute(db)
        .await?;
    }
    Ok(())
}

async fn maps_object(db: &mut PgConnection, entry: &Managed) -> Result<bool> {
    if entry.staging_only() {
        return Ok(false);
    }
    match source_state_field(entry) {
        Some(field) => maps_source_state(db, entry, field).await,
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

async fn maps_source_state(db: &mut PgConnection, entry: &Managed, field: &str) -> Result<bool> {
    let line = managed_source_line(db, entry).await?;
    let record = Record::new(&line)?;
    match (field, record.body[field].as_str()) {
        ("availability", Some("available")) | ("state", Some("finalized")) => Ok(true),
        ("availability", Some("original_cleanup_pending" | "original_missing"))
        | ("state", Some("reserved" | "staging")) => Ok(false),
        _ => Err(Error::Unproved("captured original storage state")),
    }
}

async fn managed_source_line(
    db: &mut PgConnection,
    entry: &Managed,
) -> Result<crate::importer::bundle::Line> {
    let source = &entry.source;
    let line: Vec<u8> = sqlx::query_scalar(
        "SELECT line FROM checklist.move_import_rows WHERE part=$1 AND identity=$2",
    )
    .bind(format!("records/records--{}.ndjson", source.family))
    .bind(canonical(&("records", [&source.source_ref]))?)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unproved("managed representation source"))?;
    read_projected_line(&line)
}

async fn verify_reference(db: &mut PgConnection, entry: &Managed, size: i64) -> Result<i64> {
    let source = &entry.source;
    let sha = entry.sha256.as_deref();
    let line = managed_source_line(db, entry).await?;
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
