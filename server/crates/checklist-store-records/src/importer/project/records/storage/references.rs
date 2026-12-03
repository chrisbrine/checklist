use super::Record;
use crate::importer::{
    Error, Importer, Result,
    bundle::{Managed, decimal},
    canonical, digest, digest_text,
    project::{pg_text, receipts::read_metadata},
};
use sqlx::PgConnection;
use uuid::Uuid;

impl Importer {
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

    pub(super) async fn project_reference(
        &self,
        db: &mut PgConnection,
        entry: &Managed,
    ) -> Result<()> {
        let reference = &entry.source;
        if entry.state != "captured" {
            return project_unavailable_reference(db, entry).await;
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
