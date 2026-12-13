mod operation;
mod phases;
mod triage;
mod validation;
use super::{
    Effects, TriageMembershipChange, TriageRestore, archive, assignment_kind, bump_revision,
    command_task, edit, retirement_safe, transition,
};
use checklist_domain::identity::Digest;
use checklist_store_admission::{proof::CommandId, read_receipt_payload};
use checklist_store_core::Error;
use checklist_store_projects::{Actor, CommandResult, Fault, epics, id, revision, string};
use operation::perform;
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};
use std::collections::HashSet;

pub(super) async fn apply(
    db: &mut PgConnection,
    p: &str,
    method: &str,
    args: &Value,
    effects: &mut Effects<'_>,
) -> CommandResult {
    let actor = effects.actor;
    let tasks = args["tasks"]
        .as_array()
        .filter(|rows| (1..=200).contains(&rows.len()))
        .ok_or(Error::InvalidInput)?;
    phases::validate_selection(tasks)?;
    let preview = args
        .get("preview")
        .map(|v| v.as_bool().ok_or(Error::InvalidInput))
        .transpose()?
        .unwrap_or(true);
    let undo = method == "task_bulk_undo";
    let original = if undo {
        Some(original(db, p, args, actor).await?)
    } else {
        None
    };
    let change = original
        .as_ref()
        .map_or(&args["changes"], |r| &r["changes"]);
    let mutation = Mutation {
        change,
        original: original.as_ref(),
        args,
    };
    let kind = change["kind"].as_str().ok_or(Error::InvalidInput)?;
    if !undo {
        validation::validate(db, p, kind, change).await?;
    }

    let event_start = effects.events.len();
    let (rows, count) = phases::run(db, p, tasks, &mutation, (kind, preview), effects).await?;
    let mut receipt = json!({"kind":method,"project_id":p,"command_id":actor.command_id,"preview":preview,"rows":rows,
        "affected_count":count,"changes":args.get("changes").cloned().unwrap_or(json!({})),
        "files_notice":"Unarchiving does not restore cleaned files."});
    triage::record_auto_archives(&mut receipt, &effects.events[event_start..]);
    Ok(receipt)
}

async fn original(
    db: &mut PgConnection,
    p: &str,
    args: &Value,
    actor: &Actor,
) -> Result<Value, Fault> {
    let id = string(&args["original_command_id"], 100, false)?
        .parse::<CommandId>()?
        .to_string();
    let record: Option<(Option<Value>,Option<uuid::Uuid>)>=sqlx::query_as("SELECT result::jsonb,payload_id FROM checklist.commands
        WHERE principal=$1 AND project_id=$2 AND command_id=$3 AND method='task_bulk_edit' AND state='succeeded'
            AND replay_until>statement_timestamp()").bind(&actor.principal).bind(p).bind(id).fetch_optional(&mut *db).await?;
    let data = match record {
        Some((Some(data), None)) => data,
        Some((None, Some(payload))) => read_receipt_payload(db, payload).await?,
        _ => return Err(Fault::code("UNDO_UNAVAILABLE")),
    };
    if data["kind"] != "task_bulk_edit"
        || data["preview"] != false
        || data["project_id"] != p
        || !data["rows"].is_array()
    {
        return Err(Fault::code("UNDO_UNAVAILABLE"));
    }
    Ok(data)
}

struct Mutation<'a> {
    change: &'a Value,
    original: Option<&'a Value>,
    args: &'a Value,
}

async fn undo_row<'a>(
    db: &mut PgConnection,
    p: &str,
    task_id: &str,
    task: &Value,
    original: &'a Value,
) -> Result<&'a Value, Fault> {
    let row = original["rows"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["task_id"] == task_id))
        .ok_or_else(|| Fault::code("UNDO_UNAVAILABLE"))?;
    if row["progress"] != progress(db, p, task_id, task).await? {
        return Err(Fault::code("UNDO_UNAVAILABLE"));
    }
    Ok(row)
}

fn undo_field(kind: &str, change: &Value) -> Result<&'static str, Fault> {
    let field = match kind {
        "status" => "status_id",
        "archive" if matches!(change["action"].as_str(), Some("restore" | "trash")) => "trashed",
        "archive" => "archived",
        "assignee" => "planned_assignee",
        "epic" => "epic_id",
        "tags" => "tag_ids",
        _ => return Err(Fault::code("UNDO_UNAVAILABLE")),
    };
    Ok(field)
}

fn row_failure_reason(code: &str, kind: &str, undo: bool) -> &'static str {
    match (code, kind, undo) {
        ("REVISION_CONFLICT", _, _) => {
            "This record changed. Review the current version before saving."
        }
        ("REVISION_REQUIRED", _, _) => "Read the current record before editing it.",
        ("NOT_FOUND", _, _) => "This record is not available in this project.",
        ("INVALID_INPUT", "assignee", false) => {
            "assignment_reason is required to change an existing planned assignee."
        }
        ("UNDO_CONFLICT", _, true) => {
            "The changed field was edited again. Undo preserves that newer value."
        }
        ("UNDO_TRIAGE_ARCHIVED", "triage", true) => {
            "Undo cannot restore membership because the receipt does not authorize adding to the archived prior Triage."
        }
        ("CLAIM_CONFLICT", _, true) => "This ticket has active work or review. Undo cannot apply.",
        ("CLAIM_CONFLICT", _, false) => "This ticket has active work or review. Release it first.",
        ("TRIAGE_ORCHESTRATED", "triage", _) => {
            "Only the Triage orchestrator or the owner can add members here."
        }
        ("TRIAGE_MEMBERSHIP_CONFLICT", "triage", _) => {
            "Only an orchestrator of one of the two Triages or the owner can move this ticket."
        }
        ("INVALID_TRANSITION", "triage", _) => {
            "An archived Triage or a closed or trashed ticket cannot accept this membership."
        }
        _ => "The ticket could not be changed.",
    }
}

fn ids(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

async fn memberships(db: &mut PgConnection, p: &str, task: &str) -> Result<Vec<Value>, Error> {
    Ok(sqlx::query_scalar("SELECT jsonb_build_object('id',id,'triage_id',triage_id,'task_id',task_id,'revision',revision)
        FROM checklist.triage_memberships WHERE project_id=$1 AND task_id=$2 AND exited_at IS NULL")
        .bind(p).bind(task).fetch_all(db).await?)
}

async fn progress(
    db: &mut PgConnection,
    p: &str,
    task: &str,
    ticket: &Value,
) -> Result<String, Error> {
    let rows: Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_array(kind,id,revision) FROM (
        SELECT 'attempt' AS kind,id,revision FROM checklist.attempts WHERE project_id=$1 AND task_id=$2
        UNION ALL SELECT 'review_request',id,revision FROM checklist.review_requests WHERE project_id=$1 AND task_id=$2
        UNION ALL SELECT 'review',id,revision FROM checklist.reviews WHERE project_id=$1 AND task_id=$2
        UNION ALL SELECT 'request',id,revision FROM checklist.human_requests WHERE project_id=$1 AND task_id=$2
        ) observed ORDER BY kind,id LIMIT 10001").bind(p).bind(task).fetch_all(db).await?;
    if rows.len() > 10000 {
        return Err(Error::Conflict);
    }
    Ok(Digest::canonical(&(
        rows,
        &ticket["current_manifest_id"],
        &ticket["acceptance_revision"],
        &ticket["active_attempt_id"],
        &ticket["active_verification_request_id"],
    ))?
    .to_string())
}
