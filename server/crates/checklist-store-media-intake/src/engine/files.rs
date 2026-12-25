//! Intake consumes published, immutable 4A versions. Input paths, locators and live transfer
//! handles never enter a media record. Capture and publication update only scoped references.

use super::wire::text;
use super::{Admission, Fault, Record, array, rule, stored};
use checklist_domain::{
    media_authoring::{MAX_INLINE_TEXT_BYTES, sha256},
    media_intake::MAX_SELECTED_BYTES,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::{future::Future, pin::Pin};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    object_id: Uuid,
    capture_object_id: Option<Uuid>,
    columns: Option<Value>,
}

#[derive(Clone, PartialEq, Eq, sqlx::FromRow)]
struct Object {
    id: Uuid,
    project_id: String,
    ticket_id: Option<String>,
    version: i64,
    name: String,
    size: i64,
    digest: String,
    bucket: String,
    key: String,
}

impl Object {
    fn matches(&self, row: &Value) -> bool {
        row["sha256"] == self.digest
            && row["size"] == self.size
            && row["object_version"] == self.version
    }
}

// The trusted test adapter is externally visible only in its explicit feature.
// Each type has one definition; production uses the same implementation internally.
macro_rules! inspection_types {
    ($visibility:vis) => {
/// This private locator and verified 4A proof are supplied to a trusted server adapter.
/// Neither is accepted from a client or projected in a receipt.
$visibility struct MediaFile<'a> {
    pub object_id: Uuid,
    pub object_version: i64,
    pub bucket: &'a str,
    pub key: &'a str,
    pub name: &'a str,
    pub sha256: &'a str,
    pub size: u64,
}

impl MediaFile<'_> {
    /// Run on the object byte side after reading at most the indexed length.
    /// The result carries classification only, so the caller keeps the exact
    /// index reference and the file remains available through the object edge.
    $visibility fn inspect_text(&self, bytes: &[u8]) -> Option<MediaInspection> {
        (self.text_candidate()
            && bytes.len() as u64 == self.size
            && sha256(bytes) == self.sha256
            && std::str::from_utf8(bytes).is_ok())
        .then(|| {
            MediaInspection::Text(VerifiedText {
                object_id: self.object_id,
                object_version: self.object_version,
                sha256: self.sha256.to_owned(),
                size: self.size,
            })
        })
    }

    $visibility fn text_candidate(&self) -> bool {
        self.size <= MAX_INLINE_TEXT_BYTES as u64
            && self.name.rsplit_once('.').is_some_and(|(_, extension)| {
                extension.eq_ignore_ascii_case("txt") || extension.eq_ignore_ascii_case("md")
            })
    }
}

$visibility struct VerifiedText {
    object_id: Uuid,
    object_version: i64,
    sha256: String,
    size: u64,
}

$visibility enum MediaInspection {
    Text(VerifiedText),
    Image,
    Audio,
    Video,
    Invalid(&'static str),
}

impl MediaInspection {
    fn mark(self, row: &mut Value) {
        let kind = match self {
            Self::Text(_) => "text",
            Self::Image => "image",
            Self::Audio => "audio",
            Self::Video => "video",
            Self::Invalid(reason) => {
                row["status"] = json!("invalid");
                row["error_code"] = json!(reason);
                return;
            }
        };
        row["media_kind"] = json!(kind);
        row["status"] = json!("valid");
        row.as_object_mut().expect("row").remove("error_code");
    }
}

/// The adapter classifies exact verified bytes with bounded decoders. It keeps
/// I/O outside the writer and returns None for unsupported or unsafe formats.
$visibility trait FileVerifier: Send + Sync {
    fn classify<'a>(
        &'a self,
        file: MediaFile<'a>,
    ) -> Pin<Box<dyn Future<Output = Option<MediaInspection>> + Send + 'a>>;
}

    };
}
#[cfg(feature = "media-intake-test-support")]
inspection_types!(pub);
#[cfg(not(feature = "media-intake-test-support"))]
inspection_types!(pub(super));

pub struct SelectionRows {
    rows: Vec<Value>,
    sources: Vec<(Uuid, Option<Object>, Option<Object>)>,
    round_revision: i64,
}

pub(super) async fn inspect(
    db: &mut PgConnection,
    round: &Record,
    sources: &Value,
    auth: &Admission,
) -> Result<SelectionRows, Fault> {
    let mut total = 0u64;
    let mut output = SelectionRows {
        rows: Vec::new(),
        sources: Vec::new(),
        round_revision: round.revision(),
    };
    for (index, source) in array(sources).iter().enumerate() {
        let selection = parse_source(source)?;
        let columns = selection.columns.clone().unwrap_or_else(|| json!({}));
        let source = object(db, selection.object_id, round.project(), auth, auth.owner).await?;
        let mut row = json!({"source_index":index,"columns":columns,"name":"Selected file",
            "status":"missing","error_code":"MEDIA_SOURCE_UNAVAILABLE"});
        let destination = match &source {
            Some(source) => {
                total = total
                    .checked_add(source.size as u64)
                    .filter(|n| *n <= MAX_SELECTED_BYTES)
                    .ok_or_else(|| rule("CAPACITY_EXCEEDED"))?;
                row["name"] = json!(source.name);
                let (stem, _) = source.name.rsplit_once('.').unwrap_or((&source.name, ""));
                row["stem"] = json!(stem);
                let destination = if let Some(id) = selection.capture_object_id {
                    object(db, id, round.project(), auth, false).await?
                } else {
                    (source.project_id == round.project()).then(|| source.clone())
                };
                if let Some(d) = destination.as_ref().filter(|d| {
                    d.size == source.size
                        && d.digest == source.digest
                        && round.body["task_id"] == json!(d.ticket_id)
                }) {
                    row["object_id"] = json!(d.id);
                    row["object_version"] = json!(d.version);
                    row["object_project_id"] = json!(d.project_id);
                    row["object_ticket_id"] = json!(d.ticket_id);
                }
                row["object_required"] = json!(true);
                row["sha256"] = json!(source.digest);
                row["size"] = json!(source.size);
                row["status"] = json!("unsupported");
                row["error_code"] = json!("MEDIA_UNSUPPORTED");
                destination
            }
            None => None,
        };
        output
            .sources
            .push((selection.object_id, source, destination));
        output.rows.push(row);
    }
    Ok(output)
}

impl SelectionRows {
    #[cfg(feature = "media-intake-test-support")]
    pub async fn classify_for_test(&mut self, verifier: &dyn FileVerifier) -> Result<(), Fault> {
        self.classify_bounded(verifier).await
    }

    pub(super) async fn classify_bounded(
        &mut self,
        verifier: &dyn FileVerifier,
    ) -> Result<(), Fault> {
        tokio::time::timeout(std::time::Duration::from_secs(20), self.classify(verifier))
            .await
            .map_err(|_| rule("MEDIA_SOURCE_UNAVAILABLE"))
    }

    async fn classify(&mut self, verifier: &dyn FileVerifier) {
        for (row, (_, source, _)) in self.rows.iter_mut().zip(&self.sources) {
            let Some(source) = source else { continue };
            let file = MediaFile {
                object_id: source.id,
                object_version: source.version,
                bucket: &source.bucket,
                key: &source.key,
                name: &source.name,
                sha256: &source.digest,
                size: source.size as u64,
            };
            let text_candidate = file.text_candidate();
            match verifier.classify(file).await {
                Some(MediaInspection::Text(proof))
                    if !text_candidate
                        || proof.object_id != source.id
                        || proof.object_version != source.version
                        || proof.sha256 != source.digest
                        || proof.size != source.size as u64 => {}
                Some(inspection) => inspection.mark(row),
                None => {}
            }
        }
    }

    pub(super) async fn checked_rows(
        &self,
        db: &mut PgConnection,
        round: &Record,
        auth: &Admission,
    ) -> Result<Vec<Value>, Fault> {
        if self.round_revision != round.revision() {
            return Err(rule("MEDIA_CONTEXT_CHANGED"));
        }
        for (source_id, source, dest) in &self.sources {
            let current = object(db, *source_id, round.project(), auth, auth.owner).await?;
            if current != *source {
                return Err(rule("MEDIA_CONTEXT_CHANGED"));
            }
            if let Some(destination) = dest.as_ref().filter(|d| d.id != *source_id)
                && object(db, destination.id, round.project(), auth, false)
                    .await?
                    .as_ref()
                    != Some(destination)
            {
                return Err(rule("MEDIA_CONTEXT_CHANGED"));
            }
        }
        Ok(self.rows.clone())
    }
}

pub(super) fn validate_sources(sources: &Value) -> Result<(), Fault> {
    for source in array(sources) {
        parse_source(source)?;
    }
    Ok(())
}

fn parse_source(value: &Value) -> Result<Selection, Fault> {
    let source: Selection =
        serde_json::from_value(value.clone()).map_err(|_| rule("INVALID_INPUT"))?;
    if let Some(columns) = &source.columns {
        validate_columns(columns)?;
    }
    Ok(source)
}

fn validate_columns(columns: &Value) -> Result<(), Fault> {
    let columns = columns
        .as_object()
        .filter(|columns| columns.len() <= 64)
        .ok_or_else(|| rule("INVALID_INPUT"))?;
    for (key, value) in columns {
        if key.is_empty()
            || key.len() > 256
            || key.chars().any(char::is_control)
            || !(value.is_null()
                || value.is_boolean()
                || value.is_number()
                || value.as_str().is_some_and(|s| s.len() <= 65_536))
        {
            return Err(rule("INVALID_INPUT"));
        }
        if matches!(key.as_str(), "title" | "group" | "slot") {
            text(value, if key == "title" { 2000 } else { 256 }).map_err(rule)?;
        }
    }
    Ok(())
}

async fn object(
    db: &mut PgConnection,
    id: Uuid,
    project: &str,
    auth: &Admission,
    foreign: bool,
) -> Result<Option<Object>, Fault> {
    // Owner inspection across projects checks the actual grant on the source project.
    // Workers can select only a committed upload from their own current broker binding.
    let object = sqlx::query_as::<_, Object>(
        "SELECT o.id, o.project_id::text, o.ticket_id::text, o.object_version::bigint AS version,
                o.display_name AS name, o.size::bigint, encode(o.sha256,'hex') AS digest, o.bucket, o.object_key AS key
         FROM checklist.objects o JOIN checklist.uploads u ON u.object_id=o.id
         JOIN checklist.project_grants g ON g.project_id=o.project_id AND g.issuer_id=$3
         WHERE o.id=$1 AND (o.project_id=$2 OR $4) AND o.kind='media' AND o.bucket_role='managed'
           AND o.state='available' AND u.state='published' AND g.revoked_at IS NULL
           AND o.provider_version IS NULL AND (NOT $5 OR g.workspace_id IS NULL)
           AND EXISTS (SELECT 1 FROM checklist.issuer_bindings i WHERE i.id=$3 AND i.revoked_at IS NULL)
           AND ($5 OR (u.principal=$6 AND u.issuer_id=$3 AND u.grant_generation=g.generation
                 AND u.issuer_generation=$7 AND u.authority_epoch=$8 AND u.incarnation=$9))
           AND NOT EXISTS (SELECT 1 FROM checklist.object_removal_intents d WHERE d.object_id=o.id AND d.state='admitted')
           AND (o.ticket_id IS NULL OR EXISTS (SELECT 1 FROM checklist.tickets t
                 WHERE t.project_id=o.project_id AND t.id=o.ticket_id AND NOT t.purged AND NOT t.trashed))
         FOR SHARE OF o,u,g",
    ).bind(id).bind(project).bind(&auth.issuer).bind(foreign).bind(auth.owner).bind(&auth.principal)
        .bind(auth.binding["generation"].as_i64()).bind(auth.binding["epoch"].as_i64())
        .bind(serde_json::from_value::<Uuid>(auth.binding["incarnation"].clone()).map_err(|_| rule("CANONICAL_RECORD_INVALID"))?)
        .fetch_optional(db).await?;
    Ok(object)
}

pub(super) async fn validate_capture(
    db: &mut PgConnection,
    row: &Record,
    round: &Record,
    auth: &Admission,
) -> Result<Option<&'static str>, Fault> {
    if row.body.get("object_id").is_none() {
        return Ok(
            (row.body["object_required"] == true || row.body["path"].is_string())
                .then_some("MEDIA_SOURCE_UNAVAILABLE"),
        );
    }
    let id = object_id(&row.body)?;
    let available = object(db, id, round.project(), auth, false)
        .await?
        .is_some_and(|exact| {
            exact.matches(&row.body) && round.body["task_id"] == json!(exact.ticket_id)
        });
    Ok((!available).then_some("SOURCE_CHANGED"))
}

fn object_id(body: &Value) -> Result<Uuid, Fault> {
    serde_json::from_value(body["object_id"].clone()).map_err(|_| rule("CANONICAL_RECORD_INVALID"))
}

pub(super) async fn reference(
    db: &mut PgConnection,
    row: &Record,
    family: &str,
) -> Result<(), Fault> {
    let object = object_id(&row.body)?;
    insert_link(
        db,
        object,
        row.project(),
        row.body["object_ticket_id"].as_str(),
        family,
        row.id(),
    )
    .await
}

async fn insert_link(
    db: &mut PgConnection,
    object: Uuid,
    project: &str,
    ticket: Option<&str>,
    family: &str,
    id: &str,
) -> Result<(), Fault> {
    sqlx::query(
        "INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
         VALUES($1,$2,$3,'original',$4,$5,true)
         ON CONFLICT(object_id,ref_kind,ref_id,representation) DO NOTHING",
    ).bind(object).bind(family).bind(id).bind(project).bind(ticket).execute(db).await?;
    Ok(())
}

pub(super) async fn attach_target(
    db: &mut PgConnection,
    target: &Record,
    slots: &[&Value],
) -> Result<(), Fault> {
    for slot in slots.iter().filter(|slot| slot["object_id"].is_string()) {
        insert_link(
            db,
            object_id(slot)?,
            target.project(),
            slot["object_ticket_id"].as_str(),
            super::media::TARGET,
            target.id(),
        )
        .await?;
    }
    Ok(())
}

/// Each file still lies as the capture recorded it. A successor has borrowed files of the ticket of
/// its predecessor, so the file's own ticket counts and not the one that the round names now.
pub(super) async fn check_target(
    db: &mut PgConnection,
    target: &Record,
    slots: &[&Value],
) -> Result<(), Fault> {
    for slot in slots.iter().filter(|slot| slot["media_kind"].is_string()) {
        let id = object_id(slot).map_err(|_| rule("MANAGED_ORIGINAL_UNAVAILABLE"))?;
        let hash = stored(&slot["sha256"])?;
        let exists = sqlx::query_scalar::<_, i32>(
            "SELECT 1 FROM checklist.objects o JOIN checklist.object_references r ON r.object_id=o.id
             WHERE o.id=$1 AND o.project_id=$2 AND o.ticket_id IS NOT DISTINCT FROM $3
               AND o.kind='media' AND o.bucket_role='managed' AND o.state='available'
               AND o.object_version=$4 AND o.size=$5 AND encode(o.sha256,'hex')=$6
               AND r.project_id=$2 AND r.ref_kind='media_item_target' AND r.ref_id=$7
               AND r.representation='original' AND r.active
               AND NOT EXISTS (SELECT 1 FROM checklist.object_removal_intents d WHERE d.object_id=o.id AND d.state='admitted')
             FOR SHARE OF o,r",
        ).bind(id).bind(target.project()).bind(slot["object_ticket_id"].as_str())
            .bind(slot["object_version"].as_i64()).bind(slot["size"].as_i64()).bind(hash)
            .bind(target.id()).fetch_optional(&mut *db).await?.is_some();
        if !exists {
            return Err(rule("MANAGED_ORIGINAL_UNAVAILABLE"));
        }
    }
    Ok(())
}

pub(super) async fn release(db: &mut PgConnection, record: &Record) -> Result<(), Fault> {
    sqlx::query(
        "UPDATE checklist.object_references SET active=false WHERE project_id=$1 AND ref_kind=$2
         AND ref_id=$3 AND representation='original' AND active",
    )
    .bind(record.project())
    .bind(record.family)
    .bind(record.id())
    .execute(db)
    .await?;
    Ok(())
}
