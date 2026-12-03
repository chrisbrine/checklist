use checklist_domain::project_transfer::{Bundle, Entry, string};
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use sqlx::PgConnection;

use super::{Mapper, copy_text};

impl Mapper<'_> {
    pub(super) async fn attachment(
        &mut self,
        db: &mut PgConnection,
        entry: &Entry,
        bundle: &Bundle,
    ) -> Result<(), Fault> {
        let raw = &entry.payload;
        let Some(task) = self.mapped("task", &raw["task_id"]) else {
            return Ok(());
        };
        let attachment = self.rows["attachment"][entry.id.as_str()].clone();
        let verified = bundle
            .files
            .iter()
            .find(|file| raw["path"] == file.path && file.sha256.is_some());
        if let Some(file) = verified
            && (raw["sha256"].as_str() != file.sha256.as_deref()
                || raw["size"]
                    .as_u64()
                    .zip(file.size)
                    .is_some_and(|(left, right)| left != right as u64))
        {
            return Err(Fault::code("IMPORT_CHECKSUM_MISMATCH"));
        }
        let availability = raw["availability"]
            .as_str()
            .filter(|state| matches!(*state, "original_cleaned" | "original_missing" | "damaged"))
            .unwrap_or("unavailable");
        let mut details = self.origin();
        details["source_reference_unavailable"] = json!(true);
        copy_text(
            &mut details,
            raw,
            &["description", "content_type", "media_type"],
            4_000,
        );
        let hash = raw["sha256"]
            .as_str()
            .filter(|hash| checklist_domain::project_transfer::is_digest(hash));
        let size = raw["size"].as_i64().filter(|size| *size >= 0);
        copy_original_loss(raw, availability, hash, size, &mut details)?;
        sqlx::query(
            "INSERT INTO checklist.attachments
             (project_id,id,task_id,revision,name,mode,availability,sha256,size,created_at,details)
             VALUES($1,$2,$3,1,$4,'managed',$5,decode($6,'hex'),$7,statement_timestamp(),$8)",
        )
        .bind(self.project)
        .bind(&attachment)
        .bind(task)
        .bind(string(&raw["name"], 512).unwrap_or("Imported file"))
        .bind(availability)
        .bind(hash)
        .bind(size)
        .bind(details)
        .execute(db)
        .await?;
        self.record("attachments", attachment);
        Ok(())
    }
}

fn copy_original_loss(
    raw: &Value,
    availability: &str,
    hash: Option<&str>,
    size: Option<i64>,
    details: &mut Value,
) -> Result<(), Fault> {
    let Some(loss) = raw.get("original_loss") else {
        return Ok(());
    };
    let date = loss["found_at"].as_str().is_some_and(|date| {
        time::OffsetDateTime::parse(date, &time::format_description::well_known::Rfc3339).is_ok()
    });
    if availability != "original_missing"
        || raw["mode"] != "managed"
        || loss.as_object().is_none_or(|fields| fields.len() != 3)
        || hash.is_none()
        || loss["last_known_sha256"].as_str() != hash
        || size.is_none()
        || loss["last_known_size"].as_i64() != size
        || !date
    {
        return Err(Fault::code("IMPORT_SHAPE_INVALID"));
    }
    details["original_loss"] = loss.clone();
    Ok(())
}
