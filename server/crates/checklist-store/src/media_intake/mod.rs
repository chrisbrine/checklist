//! Media intake and publication. The operation dispatcher and router mount belong to 3I.

mod capture;
mod files;
mod inspect;
mod manifest;
mod mapping;
mod objects;
mod page;
mod plans;
mod publish;
mod service;
mod staged;
mod wire;

pub use crate::media_authoring::Fault;
pub use crate::media_authoring::manifest::manifest_member_page;
pub use checklist_domain::media_intake::{METHODS, Method};
#[cfg(feature = "media-intake-test-support")]
pub use files::{FileVerifier, MediaFile, MediaInspection};
pub use objects::{MediaObjects, OriginalRead};
pub use service::{MediaIntake, OperationInput, PreparedSelection};

use crate::media_authoring::{
    self as media, Admission, Record,
    canonical::{canonical, signature},
};
use checklist_domain::media_intake::Rule;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;
use wire::{entity, revision};

const INTAKE: &str = "media_intake";
const ROW: &str = "media_intake_row";
const PLAN: &str = "media_intake_plan";
const CHUNK: &str = "media_intake_chunk";

fn rule(code: Rule) -> Fault {
    Fault::Rule(code, json!({}))
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn stored(value: &Value) -> Result<&str, Fault> {
    value
        .as_str()
        .ok_or_else(|| rule("CANONICAL_RECORD_INVALID"))
}

async fn get(
    db: &mut PgConnection,
    project: &str,
    family: &'static str,
    arg: &Value,
) -> Result<Record, Fault> {
    media::get_record(db, project, family, entity(arg).map_err(rule)?).await
}

async fn child(
    db: &mut PgConnection,
    parent: &Record,
    family: &'static str,
    id: &Value,
    key: &str,
) -> Result<Record, Fault> {
    let record = get(db, parent.project(), family, id).await?;
    if record.body[key] != parent.id() {
        return Err(rule("NOT_FOUND"));
    }
    Ok(record)
}

fn exact_revision(args: &Value, record: &Record) -> Result<(), Fault> {
    if revision(args).map_err(rule)? != record.revision() {
        return Err(Fault::Rule(
            "REVISION_CONFLICT",
            json!({"current_revision":record.revision()}),
        ));
    }
    Ok(())
}

fn author(record: &Record, auth: &Admission) -> Result<(), Fault> {
    if !auth.owner && record.body["author"] != auth.principal {
        return Err(rule("FORBIDDEN"));
    }
    Ok(())
}

async fn write_round(
    db: &mut PgConnection,
    project: &str,
    id: &Value,
    auth: &Admission,
    publication: bool,
) -> Result<(Record, Record), Fault> {
    let round = get(db, project, media::ROUND, id).await?;
    require_visible(db, &round).await?;
    match round.body["state"].as_str() {
        Some("draft") => {}
        Some("open") if auth.owner || publication => {}
        Some("open") => return Err(rule("MEDIA_ROUND_NOT_DRAFT")),
        _ => return Err(rule("MEDIA_ROUND_CLOSED")),
    }
    let head = get(db, project, media::TYPE, &round.body["type_id"]).await?;
    if !array(&head.body["adoptions"])
        .iter()
        .any(|a| a["type_revision_id"] == round.body["type_revision_id"])
        || !auth.owner && (head.body["enabled"] != true || head.body["state"] == "retired")
    {
        return Err(rule("MEDIA_TYPE_NOT_ADOPTED"));
    }
    Ok((round, head))
}

async fn require_visible(db: &mut PgConnection, round: &Record) -> Result<(), Fault> {
    // These are the canonical deletion markers. 3Gc owns advancing them under the removal fence.
    let removing: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.storage_jobs
          WHERE project_id=$1 AND media_round_id=$2 AND cause='media_round_delete'
            AND state NOT IN ('failed','canceled'))",
    )
    .bind(round.project())
    .bind(round.id())
    .fetch_one(db)
    .await?;
    if removing {
        return Err(rule("NOT_FOUND"));
    }
    Ok(())
}

async fn parts(db: &mut PgConnection, round: &Record) -> Result<(Record, Record), Fault> {
    let definition = get(
        db,
        round.project(),
        media::DEFINITION,
        &round.body["type_revision_id"],
    )
    .await?;
    let context = child(
        db,
        round,
        media::CONTEXT,
        &round.body["context_id"],
        "round_id",
    )
    .await?;
    if definition.body["type_id"] != round.body["type_id"]
        || context.body["type_revision_id"] != definition.id()
        || context.body["kind"] != "snapshot"
    {
        return Err(rule("CANONICAL_RECORD_INVALID"));
    }
    Ok((definition, context))
}

fn record(
    family: &'static str,
    project: &str,
    mut body: Value,
    references: Vec<Value>,
    auth: &Admission,
) -> Record {
    body["id"] = json!(Uuid::new_v4());
    body["revision"] = json!(1);
    body["project_id"] = json!(project);
    body["origin"] = json!(if auth.owner { "human_ui" } else { "agent" });
    body["author"] = json!(auth.principal);
    body["author_session_id"] = json!(if auth.owner { "human" } else { &auth.issuer });
    body["created_at"] = json!(
        time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .expect("UTC time")
    );
    body["record_references"] = json!(references);
    Record { family, body }
}
