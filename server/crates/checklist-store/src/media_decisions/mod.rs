//! Exact media decisions and round retirement. Route composition is owned by 3I.

mod bulk;
mod context;
mod decisions;
mod deletion;
mod examples;
mod results;
mod rework;
mod service;
mod successor;
mod terminal;

pub use checklist_domain::media_decisions::{METHODS, Method};
pub use deletion::{check_deletion_projection, project_deletion_result, recheck_round_item};
pub use service::{DeletionProgress, MediaDecisions, PreparedDeletion};
pub use successor::target_candidates;
pub use terminal::{TerminalMediaNotes, ticket_terminated};
mod warning_dispatch;

pub use crate::media_authoring::Fault;
pub(crate) use bulk::reserved_chunk_command;
use crate::media_authoring::{self as media, Admission, Record, get_record};
use checklist_domain::media_decisions::{entity, revision};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

const DECISION: &str = "media_owner_decision";
const LINK: &str = "media_rework_link";

fn rule(code: &'static str) -> Fault {
    Fault::rule(code)
}

fn string(value: &Value) -> Result<&str, Fault> {
    value
        .as_str()
        .ok_or_else(|| rule("CANONICAL_RECORD_INVALID"))
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

async fn get(
    db: &mut PgConnection,
    project: &str,
    family: &'static str,
    arg: &Value,
) -> Result<Record, Fault> {
    get_record(db, project, family, entity(arg).map_err(rule)?).await
}

async fn round(db: &mut PgConnection, project: &str, args: &Value) -> Result<Record, Fault> {
    let round = get(db, project, media::ROUND, &args["round_id"]).await?;
    if matches!(round.body["state"].as_str(), Some("deleting" | "tombstone")) {
        return Err(rule("NOT_FOUND"));
    }
    Ok(round)
}

async fn item(db: &mut PgConnection, round: &Record, arg: &Value) -> Result<Record, Fault> {
    let item = get(db, round.project(), media::ITEM, arg).await?;
    if item.body["round_id"] != round.id() {
        return Err(rule("NOT_FOUND"));
    }
    Ok(item)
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

async fn observe(
    db: &mut PgConnection,
    args: &Value,
    round: &Record,
    auth: &Admission,
    allow_attention: bool,
) -> Result<(), Fault> {
    if args["observed_context_token"] != media::rounds::token(db, round, auth).await? {
        return Err(rule("MEDIA_CONTEXT_CHANGED"));
    }
    if !allow_attention && !array(&round.body["attention_ids"]).is_empty() {
        return Err(rule("MEDIA_CONTEXT_ATTENTION"));
    }
    exact_revision(args, round)
}

async fn observed_manifest(
    db: &mut PgConnection,
    args: &Value,
    round: &Record,
) -> Result<Record, Fault> {
    if round.body["state"] != "open" || round.body["manifest_id"].is_null() {
        return Err(rule("MEDIA_MANIFEST_CHANGED"));
    }
    let manifest = get(
        db,
        round.project(),
        media::MANIFEST,
        &round.body["manifest_id"],
    )
    .await?;
    if manifest.body["round_id"] != round.id()
        || args["manifest_id"] != manifest.id()
        || args["manifest_digest"] != manifest.body["digest"]
    {
        return Err(rule("MEDIA_MANIFEST_CHANGED"));
    }
    Ok(manifest)
}

fn actor(auth: &Admission) -> Value {
    let mut value = json!({"actor":auth.principal,"actor_kind":if auth.owner {"owner"} else {"agent"},
        "origin":if auth.owner {"human_ui"} else {"agent_mcp"}, "at":timestamp()});
    if !auth.owner {
        value["session_id"] = json!(auth.issuer);
    }
    value
}

fn timestamp() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .expect("UTC time")
}

fn new_record(
    family: &'static str,
    project: &str,
    mut body: Value,
    refs: Vec<Value>,
    auth: &Admission,
) -> Record {
    body["id"] = json!(Uuid::new_v4());
    body["project_id"] = json!(project);
    body["revision"] = json!(1);
    body["origin"] = json!(if auth.owner { "human_ui" } else { "agent" });
    body["author"] = json!(auth.principal);
    body["author_session_id"] = json!(if auth.owner { "human" } else { &auth.issuer });
    body["created_at"] = json!(timestamp());
    body["record_references"] = json!(refs);
    Record { family, body }
}
