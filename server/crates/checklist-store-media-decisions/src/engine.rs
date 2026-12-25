//! Exact media decisions and round retirement. Route composition is owned by 3I.

mod bulk;
mod context;
mod decisions;
mod deletion;
mod examples;
mod results;
mod rework;
mod successor;
mod terminal;

pub use checklist_domain::media_decisions::{METHODS, Method};
pub use deletion::{check_deletion_projection, project_deletion_result, recheck_round_item};
pub use examples::{
    approved_example, example_current_matches, example_decision_matches, example_manifest_matches,
    example_source_eligible,
};
pub use media::targets::target_candidates;
pub use terminal::{TerminalMediaNotes, ticket_terminated};
mod warning_dispatch;

pub use bulk::{apply as apply_bulk, prepare as prepare_bulk, reserved_chunk_command};
use checklist_domain::media_decisions::{entity, revision};
use checklist_store_core::media_round_refusal;
pub use checklist_store_media_authoring::Fault;
use checklist_store_media_authoring::{self as media, Admission, Record, get_record};
pub use checklist_store_retention_effects::ReceiptScan;
pub use context::{apply as apply_context, build_manifest};
pub use decisions::apply as apply_decision;
pub use deletion::{
    Context as DeletionContext, Prepared as PreparedDeletionPlan, Step as DeletionStep,
    finalize as finalize_deletion, import_blockers, lock_graph as lock_deletion_graph,
    prepare_deletion, step as step_deletion,
};
pub use results::{ResultMessage, decision_result_changed, send as send_results};
pub use rework::{ReworkWrite, TaskCreation, apply as apply_rework};
use ring::aead::LessSafeKey;
use serde_json::{Value, json};
use sqlx::PgConnection;
pub use successor::apply as apply_successor;
pub use terminal::{JOB_KIND as TERMINAL_JOB_KIND, PAGE_SIZE as TERMINAL_PAGE_SIZE, Trigger};
use uuid::Uuid;

const CLOSED: &str = "MEDIA_ROUND_CLOSED";
/// The refusals of a group decision's chunk that are recorded, so that the owner can retry it.
const RECORDED: [&str; 7] = [
    "REVISION_CONFLICT",
    "MEDIA_CONTEXT_CHANGED",
    "MEDIA_CONTEXT_ATTENTION",
    "MEDIA_MANIFEST_CHANGED",
    CLOSED,
    "MEDIA_BASIS_CHANGED",
    "MEDIA_UNRESOLVED",
];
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

/// Refuse a round in a state that the command does not accept, or a published one without its
/// manifest.
fn round_state(round: &Record, method: Method) -> Result<(), Fault> {
    let (code, allowed) = match method {
        Method::RoundSuccessor => ("MEDIA_ROUND_NO_SUCCESSOR", ["open", "closed"].as_slice()),
        Method::Suggest | Method::DismissSuggestion | Method::RoundSendResult => {
            (CLOSED, ["draft", "open"].as_slice())
        }
        _ => (CLOSED, ["open"].as_slice()),
    };
    let (state, manifest) = (&round.body["state"], &round.body["manifest_id"]);
    if allowed.iter().any(|name| state == name) && (state == "draft" || manifest.is_string()) {
        return Ok(());
    }
    let details = media_round_refusal::details(method.name(), &round.body, allowed);
    Err(Fault::Rule(code, details))
}

/// The manifest of the round, which the caller must name exactly.
async fn observed_manifest(
    db: &mut PgConnection,
    args: &Value,
    round: &Record,
) -> Result<Record, Fault> {
    let id = &round.body["manifest_id"];
    let manifest = get(db, round.project(), media::MANIFEST, id).await?;
    let digest = &manifest.body["digest"];
    let named = args["manifest_id"] == *id && args["manifest_digest"] == *digest;
    if !named || manifest.body["round_id"] != round.id() {
        let current = json!({"round_id":round.id(),"current_manifest_id":id,
            "current_manifest_digest":digest,
            "next_step":"Read the round and check its items, then send the current manifest."});
        return Err(Fault::Rule("MEDIA_MANIFEST_CHANGED", current));
    }
    Ok(manifest)
}

/// The manifest that a decision or suggestion names. A Draft has none, so naming one is refused.
async fn pinned_manifest(
    db: &mut PgConnection,
    args: &Value,
    round: &Record,
) -> Result<Option<Record>, Fault> {
    if round.body["state"] != "draft" {
        return observed_manifest(db, args, round).await.map(Some);
    }
    if args.get("manifest_id").is_none() && args.get("manifest_digest").is_none() {
        return Ok(None);
    }
    let none = json!({"round_id":round.id(),"current_manifest_id":null,"current_manifest_digest":null,
        "next_step":"A Draft has no manifest: leave out manifest_id and manifest_digest."});
    Err(Fault::Rule("MEDIA_MANIFEST_CHANGED", none))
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

pub async fn read(
    db: &mut PgConnection,
    method: Method,
    project: &str,
    args: &Value,
    auth: &Admission,
    cursor_key: &LessSafeKey,
) -> Result<Value, Fault> {
    match method {
        Method::BulkGet => bulk::read(db, project, args).await,
        Method::DecisionList => decisions::list(db, project, args, auth, cursor_key).await,
        Method::ReworkPreview => rework::preview(db, project, args, auth).await,
        Method::DeletionGet => deletion::read(db, project, args, auth, cursor_key).await,
        Method::ApprovedExamples => examples::list(db, project, args, auth, cursor_key).await,
        _ => Err(rule("INVALID_INPUT")),
    }
}
