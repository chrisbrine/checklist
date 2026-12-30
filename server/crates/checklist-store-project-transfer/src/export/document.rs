use std::collections::BTreeMap;

use checklist_domain::project_transfer::{MAX_DOCUMENT, project_history};
use checklist_store_core::Error;
use checklist_store_projects::Fault;
use serde_json::{Map, Value, json};

use super::layout::{IMMUTABLE_MEDIA, JOINS, MEDIA, RELATED, STANDARD};

const MAX_ROWS: usize = 30_000;
const INCOMPLETE: &str = "MEDIA_CAPTURE_INCOMPLETE";

pub(super) struct Document {
    families: Map<String, Value>,
    bytes: usize,
    rows: usize,
}

impl Document {
    pub(super) fn new(project: Value, time: String) -> Result<Self, Error> {
        let bytes = encoded_size(&project)?;
        let mut families = Map::from_iter([
            ("format".into(), json!("checklist-project")),
            ("schema_version".into(), json!(1)),
            ("exported_at".into(), json!(time)),
            ("project".into(), project),
            (
                "file_manifest".into(),
                json!({"managed_bytes_included":false}),
            ),
        ]);
        for family in MEDIA
            .iter()
            .chain(RELATED)
            .copied()
            .chain(STANDARD.iter().map(|row| row.0))
            .chain(JOINS.iter().map(|row| row.0))
            .chain(["task", "group"])
        {
            families.insert(family.into(), json!([]));
        }
        Ok(Self {
            families,
            bytes,
            rows: 1,
        })
    }

    pub(super) fn row(&mut self, family: &str, value: Value) -> Result<(), Fault> {
        let value = project_history(value);
        self.bytes += encoded_size(&value)? + 1;
        self.rows += 1;
        self.limits()?;
        self.families
            .get_mut(family)
            .and_then(Value::as_array_mut)
            .ok_or(Error::Conflict)?
            .push(value);
        Ok(())
    }

    fn limits(&self) -> Result<(), Fault> {
        if self.bytes > MAX_DOCUMENT || self.rows > MAX_ROWS {
            return Err(Fault::code("RESULT_TOO_LARGE"));
        }
        Ok(())
    }

    pub(super) fn finish(mut self) -> Result<Value, Fault> {
        self.add_capture_index()?;
        self.validate_media()?;
        Ok(Value::Object(self.families))
    }

    fn add_capture_index(&mut self) -> Result<(), Fault> {
        let jobs = self.families["storage_job"]
            .as_array()
            .ok_or(Error::Conflict)?;
        let pending: Vec<_> = jobs
            .iter()
            .filter(|job| job["kind"] == "attachment_import" && job["state"] != "committed")
            .map(|job| &job["id"])
            .collect();
        self.families.insert(
            "media_capture".into(),
            json!({
                "format":1,"staging_bytes_included":false,"ownership":"committed_only",
                "uncommitted_import_job_ids":pending
            }),
        );
        Ok(())
    }

    fn validate_media(&self) -> Result<(), Fault> {
        let records = self
            .families
            .iter()
            .filter_map(|(family, rows)| rows.as_array().map(|rows| (family.as_str(), rows)))
            .flat_map(|(family, rows)| {
                rows.iter()
                    .filter_map(move |row| Some(((family, row["id"].as_str()?), row)))
            })
            .chain(std::iter::once((
                (
                    "project",
                    self.families["project"]["id"]
                        .as_str()
                        .ok_or(Error::Conflict)?,
                ),
                &self.families["project"],
            )))
            .collect::<BTreeMap<_, _>>();
        let find = |family: &str, id: &Value| {
            id.as_str()
                .and_then(|id| records.get(&(family, id)).copied())
                .ok_or(Fault::code(INCOMPLETE))
        };
        self.validate_attachments(&find)?;
        for family in MEDIA {
            self.validate_media_family(family, &find)?;
        }
        Ok(())
    }

    fn validate_media_family<'a>(
        &'a self,
        family: &str,
        find: &impl Fn(&str, &Value) -> Result<&'a Value, Fault>,
    ) -> Result<(), Fault> {
        for row in self.families[family].as_array().ok_or(Error::Conflict)? {
            validate_media_references(row, find)?;
        }
        Ok(())
    }

    fn validate_attachments<'a>(
        &'a self,
        find: &impl Fn(&str, &Value) -> Result<&'a Value, Fault>,
    ) -> Result<(), Fault> {
        validate_document_attachments(&self.families, find)
    }
}

fn hold_matches_attachment(owner: &Value, attachment: &Value, hold: &Value) -> bool {
    owner["kind"] == "media_attachment_owner"
        && owner["owner_kind"] == hold["owner_kind"]
        && attachment["mode"] == "managed"
        && hold["sha256"].is_string()
        && hold["size"].is_u64()
        && hold["sha256"] == attachment["sha256"]
        && hold["size"] == attachment["size"]
}

fn validate_document_attachments<'a>(
    families: &'a serde_json::Map<String, Value>,
    find: &impl Fn(&str, &Value) -> Result<&'a Value, Fault>,
) -> Result<(), Fault> {
    for job in families["storage_job"].as_array().ok_or(Error::Conflict)? {
        if job["kind"] != "attachment_import" {
            continue;
        }
        let owner = find("storage_job", &job["attachment_owner_id"])?;
        if owner["kind"] != "media_attachment_owner"
            || owner["owner_kind"] != job["attachment_owner_kind"]
        {
            return Err(Fault::code(INCOMPLETE));
        }
    }
    for hold in families["storage_hold"].as_array().ok_or(Error::Conflict)? {
        let owner = find("storage_job", &hold["owner_id"])?;
        let attachment = find("attachment", &hold["attachment_id"])?;
        if !hold_matches_attachment(owner, attachment, hold) {
            return Err(Fault::code(INCOMPLETE));
        }
    }
    Ok(())
}

fn encoded_size(value: &Value) -> Result<usize, Error> {
    Ok(serde_json::to_vec(value)
        .map_err(|_| Error::InvalidInput)?
        .len())
}

fn validate_media_references<'a>(
    row: &Value,
    find: &impl Fn(&str, &Value) -> Result<&'a Value, Fault>,
) -> Result<(), Fault> {
    for reference in row["record_references"]
        .as_array()
        .ok_or(Fault::code(INCOMPLETE))?
    {
        let family = reference["type"].as_str().ok_or(Fault::code(INCOMPLETE))?;
        let target = find(family, &reference["id"])?;
        match reference.get("revision") {
            Some(revision) if revision == &target["revision"] => {}
            None if !IMMUTABLE_MEDIA.contains(&family) => {}
            _ => return Err(Fault::code(INCOMPLETE)),
        }
    }
    Ok(())
}
