//! Tickets, prerequisites, and scoped read projections.

mod acceptance;
mod bulk;
mod create;
mod edit;
mod effects;
use edit::apply as edit;
pub use effects::{
    ChangeTriageMembership, Effects, TerminalTransition, TriageMembershipChange, TriageRestore,
};
mod fields;

use create::create;
use fields::{
    assignment, assignment_provenance, replace_tags, starter_fields, starter_limits, validate_kind,
    validate_priority, validate_tags,
};
mod relations;
mod retire;

use crate::{bump_revision, get, has_work, raw, retirement_safe, task_ref};
use checklist_domain::tickets::{action_category, closing};
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use checklist_store_projects::{Actor, CommandResult, Fault, epics, id, revision, string};
use retire::validate_transition;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub async fn write(
    db: &mut PgConnection,
    p: &str,
    method: &str,
    args: &Value,
    effects: &mut Effects<'_>,
) -> CommandResult {
    let actor = effects.actor;
    match method {
        "task_edit" | "task_transition" | "task_archive" => {
            let task = command_task(db, p, args).await?;
            let id = task["id"].as_str().ok_or(Error::Conflict)?;
            match method {
                "task_edit" => edit(db, p, &task, args, actor, effects.events).await?,
                "task_transition" => transition(db, p, &task, args, None, effects).await?,
                _ => archive(db, p, &task, args, effects).await?,
            };
            let result = get(db, p, id).await?;
            materialize_write(db, (p, id), method, args, effects, result).await
        }
        "task_create" => create(db, p, args, actor, effects.events).await,
        "task_link" => relations::link(db, p, args, effects).await,
        "relation_import" => relations::import(db, p, args, effects).await,
        "task_bulk_edit" | "task_bulk_undo" => bulk::apply(db, p, method, args, effects).await,
        _ => Err(Fault::code("INVALID_INPUT")),
    }
}

async fn command_task(db: &mut PgConnection, p: &str, args: &Value) -> CommandResult {
    let r = match args.get("task_id") {
        Some(value) => raw(db, p, id(value)?).await?,
        None => task_ref(db, p, string(&args["key"], 4000, false)?).await?,
    };
    if r["purged"] == true {
        return Err(Fault::code("NOT_FOUND"));
    }
    revision(args, r["revision"].as_i64().ok_or(Error::Conflict)?)?;
    Ok(r)
}

fn assignment_kind(value: &Value) -> &str {
    value.as_str().or(value["kind"].as_str()).unwrap_or("unassigned")
}

const PATCH_KEYS: &[&str] = &[
    "title", "brief", "kind", "priority", "order", "planned_assignee",
    "assignment_reason", "epic_id", "tag_ids", "acceptance", "readiness", "starter_fields",
];

fn validated_patch(args: &Value) -> Result<&serde_json::Map<String, Value>, Fault> {
    let patch = args["patch"].as_object().ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    if patch.keys().any(|key| !PATCH_KEYS.contains(&key.as_str())) {
        return Err(Fault::code("INVALID_INPUT"));
    }
    Ok(patch)
}

async fn status_for(db: &mut PgConnection, p: &str, category: &str) -> CommandResult {
    let status: Option<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(s) FROM checklist.statuses s
        WHERE project_id=$1 AND category=$2 AND NOT retired ORDER BY storage_order LIMIT 1",
    )
    .bind(p)
    .bind(category)
    .fetch_optional(db)
    .await?;
    status.ok_or_else(|| Fault::code("INVALID_TRANSITION"))
}

async fn transition(
    db: &mut PgConnection,
    p: &str,
    task: &Value,
    args: &Value,
    undo_manifest: Option<Option<&str>>,
    effects: &mut Effects<'_>,
) -> Result<i64, Fault> {
    let actor = effects.actor;
    let task_id = task["id"].as_str().ok_or(Error::Conflict)?;
    let checked = validate_transition(db, p, task, args, undo_manifest.is_some()).await?;
    if checked.reopening && task["disposition"] == "superseded" {
        relations::reopen(db, p, task_id, actor, effects.events).await?;
    }
    let terminal = closing(&checked.category);
    let (is_undo, restore_manifest) = match undo_manifest {
        Some(manifest) => (true, manifest),
        None => (false, None),
    };
    let rev: i64 = sqlx::query_scalar("UPDATE checklist.tickets SET status_id=$3,revision=revision+1,updated_at=statement_timestamp(),
        closed_at=CASE WHEN $4 THEN COALESCE(closed_at,statement_timestamp()) WHEN $5 THEN NULL ELSE closed_at END,
        close_activity_at=CASE WHEN $4 THEN statement_timestamp() WHEN $5 THEN NULL ELSE close_activity_at END,
        current_manifest_id=CASE WHEN $6 THEN $7 WHEN $5 THEN NULL ELSE current_manifest_id END,
        details=CASE WHEN $5 THEN (details-'completed_at'-'release_hold') || jsonb_build_object('reopened_at',statement_timestamp())
                     ELSE details END WHERE project_id=$1 AND id=$2 RETURNING revision::bigint")
        .bind(p).bind(task_id).bind(checked.target["id"].as_str()).bind(terminal).bind(checked.reopening)
        .bind(is_undo).bind(restore_manifest).fetch_one(&mut *db).await?;
    if terminal || checked.reopening {
        checklist_store_retention_effects::ticket_status_changed(db, p, task_id).await?;
    }
    if matches!(checked.category.as_str(), "canceled" | "cancelled") {
        retire::dismiss_open_actions(db, p, task_id).await?;
    }
    if terminal {
        effects.finish(db, p, task_id).await?;
    }
    let display = actor.display(db, p).await?;
    effects.events.push(actor.event(
        p,
        (task_id, "task"),
        "task_transitioned",
        rev,
        json!({"status":checked.target["name"],"reason":checked.reason,"actor_display":display,
        "from_status_id":task["status_id"],"to_status_id":checked.target["id"]}),
    ));
    Ok(rev)
}

fn transition_reason<'a>(
    args: &'a Value,
    reopening: bool,
    category: &str,
) -> Result<&'a str, Fault> {
    let mandatory = reopening || category == "canceled" || category == "cancelled";
    let reason = args
        .get("reason")
        .map(|v| string(v, 4000, !mandatory))
        .transpose()?
        .unwrap_or_default();
    if mandatory && reason.trim().is_empty() {
        return Err(Fault::code("INVALID_INPUT"));
    }
    Ok(reason)
}

async fn archive(
    db: &mut PgConnection,
    p: &str,
    task: &Value,
    args: &Value,
    effects: &mut Effects<'_>,
) -> Result<i64, Fault> {
    retirement_safe(db, p, task).await?;
    let id = task["id"].as_str().ok_or(Error::Conflict)?;
    let action = args["action"].as_str().unwrap_or("archive");
    if action == "archive" && args["cleanup"] == true {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let (archived, trashed) = archive_flags(action)?;
    if action == "unarchive" {
        prepare_unarchive(db, p, id, args).await?;
    }
    let reason = args.get("reason").map(|v| string(v, 4000, true)).transpose()?.unwrap_or_default();
    let rev: i64 = sqlx::query_scalar("UPDATE checklist.tickets SET archived=COALESCE($3,archived),trashed=COALESCE($4,trashed),
        details=details || CASE WHEN $3 IS TRUE THEN jsonb_build_object('archived_at',statement_timestamp())
            WHEN $4 IS TRUE THEN jsonb_build_object('trashed_at',statement_timestamp(),'trash_reason',$5::text) ELSE '{}'::jsonb END,
        revision=revision+1,updated_at=statement_timestamp() WHERE project_id=$1 AND id=$2 RETURNING revision::bigint")
        .bind(p).bind(id).bind(archived).bind(trashed).bind(reason).fetch_one(&mut *db).await?;
    finish_archive(db, p, task, (id, action), effects).await?;
    let mut audit = json!({"origin":effects.actor.origin()});
    if !reason.trim().is_empty() {
        audit["reason"] = json!(reason);
    }
    effects.events.push(effects.actor.event(p, (id, "task"), &format!("task_{action}"), rev, audit));
    Ok(rev)
}

fn archive_flags(action: &str) -> Result<(Option<bool>, Option<bool>), Fault> {
    match action {
        "archive" => Ok((Some(true), None)),
        "unarchive" => Ok((Some(false), None)),
        "trash" => Ok((None, Some(true))),
        "restore" => Ok((None, Some(false))),
        _ => Err(Fault::code("INVALID_INPUT")),
    }
}

async fn prepare_unarchive(db: &mut PgConnection, p: &str, id: &str, args: &Value) -> Result<(), Fault> {
    if args["undo"] == true && cleaned_originals(db, p, id).await? != 0 {
        return Err(Fault::code("UNDO_UNAVAILABLE"));
    }
    checklist_store_retention_effects::cancel_for_unarchive(db, p, id).await?;
    Ok(())
}

async fn finish_archive(
    db: &mut PgConnection,
    p: &str,
    task: &Value,
    (id, action): (&str, &str),
    effects: &mut Effects<'_>,
) -> Result<(), Fault> {
    if action == "trash" {
        effects.finish(db, p, id).await?;
    } else if action == "restore" && task["trashed"] == true {
        retire::close_stale_trashed_membership(db, p, id).await?;
    }
    Ok(())
}

async fn cleaned_originals(db: &mut PgConnection, p: &str, id: &str) -> Result<i64, Error> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM checklist.attachments
         WHERE project_id=$1 AND task_id=$2 AND availability='original_cleaned'",
    ).bind(p).bind(id).fetch_one(db).await?)
}

async fn materialize_write(
    db: &mut PgConnection,
    scope: (&str, &str),
    method: &str,
    args: &Value,
    effects: &Effects<'_>,
    mut result: Value,
) -> CommandResult {
    let (p, id) = scope;
    if method == "task_transition" {
        // The new event is finalized after materializing the reply.
        let event = effects.events.last().ok_or(Error::Conflict)?;
        result
            .as_object_mut()
            .ok_or(Error::Conflict)?
            .remove("status_reason");
        if let Some(reason) = event.payload["reason"]
            .as_str()
            .filter(|r| !r.trim().is_empty())
        {
            result["status_reason"] = json!({"text":reason,"actor":effects.actor.principal,
                        "actor_display":event.payload["actor_display"],"at":result["updated_at"]});
        }
        if result["trashed"] != true && result["purged"] != true && let Some(cat) = result["status_category"].as_str().filter(|c| closing(c)).map(str::to_owned) {
            let viewer = effects.actor.proof.is_none().then_some(effects.actor.issuer.as_str());
            result["closeout"] = checklist_store_projects::closeout::load(db, p, id, &cat, viewer).await?;
        }
    } else if method == "task_archive"
        && matches!(
            args["action"].as_str().unwrap_or("archive"),
            "archive" | "unarchive"
        )
    {
        result["cleaned_original_count"] = json!(cleaned_originals(db, p, id).await?);
    }
    Ok(result)
}

async fn transition_target(
    db: &mut PgConnection,
    p: &str,
    args: &Value,
    action: &str,
) -> Result<Value, Fault> {
    if let Some(raw) = args.get("target_status_id").or_else(|| args.get("status_id")) {
        let target = id(raw)?;
        Ok(sqlx::query_scalar(
            "SELECT to_jsonb(s) FROM checklist.statuses s WHERE project_id=$1 AND id=$2",
        ).bind(p).bind(target).fetch_optional(&mut *db).await?.ok_or(Error::NotFound)?)
    } else {
        let category = action_category(action).ok_or_else(|| Fault::code("INVALID_TRANSITION"))?;
        status_for(db, p, category).await
    }
}
