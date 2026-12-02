use super::{
    archive, assignment_kind, command_task, edit, retirement_safe, transition, validate_tags,
};
use crate::{
    Error,
    events::EventDraft,
    projects::{Actor, CommandResult, Fault, epics, id, read_receipt_payload, revision, string},
};
use checklist_domain::{identity::Digest, tickets::action_category};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};
use std::collections::HashSet;

pub(super) async fn apply(
    db: &mut PgConnection,
    p: &str,
    method: &str,
    args: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> CommandResult {
    let tasks = args["tasks"]
        .as_array()
        .filter(|rows| (1..=200).contains(&rows.len()))
        .ok_or(Error::InvalidInput)?;
    let mut selected = HashSet::new();
    for task in tasks {
        let id = id(&task["task_id"])?;
        if task.as_object().map_or(0, |v| v.len()) != 2
            || task["expected_revision"]
                .as_i64()
                .is_none_or(|rev| rev <= 0)
            || !selected.insert(id)
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
    }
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
    let kind = change["kind"].as_str().ok_or(Error::InvalidInput)?;
    if !undo {
        validate_change(db, p, kind, change).await?;
    }

    let mut rows = Vec::with_capacity(tasks.len());
    for input in tasks {
        let task = input["task_id"].as_str().ok_or(Error::InvalidInput)?;
        let mut row = json!({"task_id":task,"eligible":false});
        let result = match super::raw(db, p, task).await {
            Ok(before) => {
                row["key"] = before["key"].clone();
                row["current_revision"] = before["revision"].clone();
                let mut check = db.begin().await?;
                let result = perform(
                    &mut check,
                    p,
                    input,
                    &before,
                    change,
                    original.as_ref(),
                    args,
                    actor,
                    &mut Vec::new(),
                )
                .await;
                check.rollback().await?;
                result
            }
            Err(error) => Err(Fault::from(error)),
        };
        match result {
            Ok(_) => row["eligible"] = json!(true),
            Err(Fault::Rule(code, _)) => {
                row["code"] = json!(code);
                row["reason"] = json!(row_failure_reason(code, kind, undo));
            }
            Err(Fault::Store(error)) => return Err(Fault::Store(error)),
        }
        rows.push(row);
    }
    let count = rows.iter().filter(|row| row["eligible"] == true).count();
    if !preview {
        if count != rows.len() {
            return Err(Fault::Rule(
                "BULK_CONFLICT",
                json!({"rows":rows,"affected_count":count}),
            ));
        }
        for (input, row) in tasks.iter().zip(&mut rows) {
            let task = id(&input["task_id"])?;
            let before = command_task(db, p, input).await?;
            let before_triages = memberships(db, p, task).await?;
            let rev = perform(
                db,
                p,
                input,
                &before,
                change,
                original.as_ref(),
                args,
                actor,
                events,
            )
            .await?;
            let after = super::raw(db, p, task).await?;
            row["after_revision"] = json!(rev);
            row["progress"] = json!(progress(db, p, task, &after).await?);
            row["before"] = before;
            row["after"] = after;
            row["before_triages"] = json!(before_triages);
            row["after_triages"] = json!(memberships(db, p, task).await?);
            events.push(actor.event(p,task,"task",if undo {"task_bulk_undone"} else {"task_bulk_changed"},
                rev,json!({"command_id":actor.command_id,"change":args.get("changes").cloned().unwrap_or(json!({}))})));
        }
        let mut event = actor.event(
            p,
            p,
            "project",
            method,
            1,
            json!({"command_id":actor.command_id,"affected_count":count}),
        );
        event.entity_id = None;
        event.entity_revision = None;
        events.push(event);
    }
    Ok(
        json!({"kind":method,"project_id":p,"command_id":actor.command_id,"preview":preview,"rows":rows,
        "affected_count":count,"changes":args.get("changes").cloned().unwrap_or(json!({})),
        "files_notice":"Unarchiving does not restore cleaned files."}),
    )
}

async fn original(
    db: &mut PgConnection,
    p: &str,
    args: &Value,
    actor: &Actor,
) -> Result<Value, Fault> {
    let id = string(&args["original_command_id"], 100, false)?
        .parse::<crate::admission::CommandId>()?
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

async fn validate_change(
    db: &mut PgConnection,
    p: &str,
    kind: &str,
    change: &Value,
) -> Result<(), Fault> {
    let keys: &[&str] = match kind {
        "status" => &["action", "reason"],
        "archive" => &["action"],
        "tags" => &["add", "remove"],
        "assignee" => &["planned_assignee", "assignment_reason"],
        "epic" => &["epic_id"],
        _ => return Err(Fault::code("INVALID_INPUT")),
    };
    if change.as_object().is_none_or(|fields| {
        fields
            .keys()
            .any(|key| key != "kind" && !keys.contains(&key.as_str()))
    }) {
        return Err(Fault::code("INVALID_INPUT"));
    }
    match kind {
        "status" => {
            let action = string(&change["action"], 40, false)?;
            if action_category(action).is_none() {
                return Err(Fault::code("INVALID_INPUT"));
            }
            let mandatory = matches!(action, "reopen" | "cancel");
            if mandatory || change.get("reason").is_some() {
                string(&change["reason"], 4000, !mandatory)?;
            }
        }
        "archive" => {
            if !change["action"].as_str().is_some_and(|action| {
                matches!(action, "archive" | "unarchive" | "trash" | "restore")
            }) {
                return Err(Fault::code("INVALID_INPUT"));
            }
        }
        "tags" => {
            let add = validate_tags(db, p, change.get("add")).await?;
            let remove = validate_tags(db, p, change.get("remove")).await?;
            if (add.is_empty() && remove.is_empty()) || add.iter().any(|id| remove.contains(id)) {
                return Err(Fault::code("INVALID_INPUT"));
            }
        }
        "assignee" => {
            if change.get("planned_assignee").is_none() {
                return Err(Fault::code("INVALID_INPUT"));
            }
        }
        "epic" => {
            id(&change["epic_id"]).map_err(|_| Fault::code("EPIC_REQUIRED"))?;
        }
        _ => unreachable!(),
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn perform(
    db: &mut PgConnection,
    p: &str,
    input: &Value,
    task: &Value,
    change: &Value,
    original: Option<&Value>,
    args: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> Result<i64, Fault> {
    revision(input, task["revision"].as_i64().ok_or(Error::Conflict)?)?;
    let task_id = id(&task["id"])?;
    if super::has_work(task) {
        return Err(Fault::code("CLAIM_CONFLICT"));
    }
    if !matches!(
        change["kind"].as_str(),
        Some("status" | "archive" | "assignee")
    ) {
        retirement_safe(db, p, task).await?;
    }
    let kind = change["kind"].as_str().ok_or(Error::InvalidInput)?;
    let mut call = input.clone();
    let mut compensation = change.clone();
    if let Some(orig) = original {
        let row = orig["rows"]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["task_id"] == task_id))
            .ok_or_else(|| Fault::code("UNDO_UNAVAILABLE"))?;
        let before = &row["before"];
        let after = &row["after"];
        if row["progress"] != progress(db, p, task_id, task).await? {
            return Err(Fault::code("UNDO_UNAVAILABLE"));
        }
        let field = match kind {
            "status" => "status_id",
            "archive" if matches!(change["action"].as_str(), Some("restore" | "trash")) => {
                "trashed"
            }
            "archive" => "archived",
            "assignee" => "planned_assignee",
            "epic" => "epic_id",
            "tags" => "tag_ids",
            _ => return Err(Fault::code("UNDO_UNAVAILABLE")),
        };
        if kind != "tags" && task[field] != after[field] {
            return Err(Fault::code("UNDO_CONFLICT"));
        }
        match kind {
            "status" => {
                if before["disposition"] != after["disposition"]
                    || before["duplicate_of_task_id"] != after["duplicate_of_task_id"]
                {
                    return Err(Fault::code("UNDO_UNAVAILABLE"));
                }
                let further = args
                    .get("reason")
                    .map(|v| string(v, 4000, true))
                    .transpose()?
                    .unwrap_or_default();
                let mut reason = format!(
                    "Undo of bulk change {}",
                    orig["command_id"].as_str().ok_or(Error::Conflict)?
                );
                if !further.trim().is_empty() {
                    reason.push_str(": ");
                    reason.push_str(further.trim());
                }
                if reason.len() > 4000 {
                    return Err(Fault::code("INVALID_INPUT"));
                }
                call["target_status_id"] = before["status_id"].clone();
                call["reason"] = json!(reason);
                return transition(db, p, task, &call, actor, events).await;
            }
            "archive" => {
                compensation["action"] = json!(match (field, before[field] == true) {
                    ("trashed", true) => "trash",
                    ("trashed", false) => "restore",
                    (_, true) => "archive",
                    (_, false) => "unarchive",
                });
            }
            "tags" => {
                let old = ids(&before[field]);
                let new = ids(&after[field]);
                compensation["add"] = json!(
                    old.iter()
                        .filter(|id| !new.contains(id))
                        .collect::<Vec<_>>()
                );
                compensation["remove"] = json!(
                    new.iter()
                        .filter(|id| !old.contains(id))
                        .collect::<Vec<_>>()
                );
            }
            "epic" => compensation["epic_id"] = before[field].clone(),
            "assignee" => {
                compensation["planned_assignee"] =
                    before.get(field).cloned().unwrap_or(json!("unassigned"));
                compensation["assignment_reason"] =
                    if task["assignment_reason"] == after["assignment_reason"] {
                        before["assignment_reason"].clone()
                    } else {
                        task["assignment_reason"].clone()
                    };
            }
            _ => return Err(Fault::code("UNDO_UNAVAILABLE")),
        }
    }
    match kind {
        "status" => {
            call["action"] = compensation["action"].clone();
            if let Some(reason) = compensation.get("reason") {
                call["reason"] = reason.clone();
            }
            transition(db, p, task, &call, actor, events).await
        }
        "archive" => {
            if actor.proof.is_none()
                && crate::projects::project(db, p).await?["policy"]["agent_rule_changes"]
                    == "owner_only"
            {
                return Err(Fault::code("POLICY_DENIED"));
            }
            call["action"] = compensation["action"].clone();
            let result = archive(db, p, task, &call, actor, events).await?;
            if let Some(orig) = original {
                let row = orig["rows"]
                    .as_array()
                    .and_then(|rows| rows.iter().find(|row| row["task_id"] == task_id))
                    .ok_or(Error::Conflict)?;
                if matches!(change["action"].as_str(), Some("archive" | "unarchive"))
                    && task["archived_at"] == row["after"]["archived_at"]
                {
                    sqlx::query("UPDATE checklist.tickets SET details=(details-'archived_at') ||
                        CASE WHEN $3::text IS NULL THEN '{}'::jsonb ELSE jsonb_build_object('archived_at',$3::text) END
                        WHERE project_id=$1 AND id=$2").bind(p).bind(task_id).bind(row["before"]["archived_at"].as_str()).execute(&mut *db).await?;
                }
            }
            Ok(result)
        }
        "tags" => {
            let remove = ids(&compensation["remove"]);
            let mut tags = ids(&task["tag_ids"]);
            tags.retain(|tag| !remove.contains(tag));
            for tag in ids(&compensation["add"]) {
                if !tags.contains(&tag) {
                    tags.push(tag);
                }
            }
            call["patch"] = json!({"tag_ids":tags});
            edit(db, p, task, &call, actor, events).await
        }
        "assignee" => {
            call["patch"] = json!({"planned_assignee":compensation["planned_assignee"]});
            if let Some(reason) = compensation.get("assignment_reason") {
                call["patch"]["assignment_reason"] = reason.clone();
            }
            let clear_reason = original.is_some()
                && call["patch"]["assignment_reason"].is_null()
                && assignment_kind(&call["patch"]["planned_assignee"]) != "agent";
            if original.is_some() && call["patch"]["assignment_reason"].is_null() {
                call["patch"]["assignment_reason"] = json!("Undo bulk assignment");
            }
            let rev = edit(db, p, task, &call, actor, events).await?;
            if clear_reason {
                sqlx::query(
                    "UPDATE checklist.tickets SET details=details-'assignment_reason'
                    WHERE project_id=$1 AND id=$2",
                )
                .bind(p)
                .bind(task_id)
                .execute(&mut *db)
                .await?;
            }
            Ok(rev)
        }
        "epic" => {
            let target = id(&compensation["epic_id"])?;
            let source = task["epic_id"].as_str();
            let target_revision = epics::get(db, p, target).await?["revision"].clone();
            call["action"] = json!("move");
            call["group_id"] = json!(target);
            call["expected_task_revision"] = call["expected_revision"].clone();
            call["expected_revision"] = target_revision;
            if let Some(source) = source {
                call["from_epic_id"] = json!(source);
                call["from_epic_revision"] = epics::get(db, p, source).await?["revision"].clone();
            }
            epics::membership(db, p, &call, actor, events).await
        }
        _ => Err(Fault::code("INVALID_INPUT")),
    }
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
        ("CLAIM_CONFLICT", _, true) => "This ticket has active work or review. Undo cannot apply.",
        ("CLAIM_CONFLICT", _, false) => "This ticket has active work or review. Release it first.",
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
