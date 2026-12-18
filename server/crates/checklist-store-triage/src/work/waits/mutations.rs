//! Admitted mutations for coordination waits (`work_wait_record`, CL-651).

use super::validate::{
    TargetSpec, check_duplicate_active, emit_wait_event, load_wait_for_update, require_wait_id,
    resolve_target, verify_responsible_session, verify_target,
};
use super::{ensure_ticket_exists, optional_id, verified_project_session};
use crate::work::TriageWrite;
use checklist_store_projects::{
    CommandResult, Fault, new_id, revision,
    waits::{
        COORDINATION_WAIT_FAMILY, COORDINATION_WAIT_SESSION_FAMILY, dedup_key, load_wait_by_id,
        parse_release_event, parse_responsible_party, session_index_id, validate_reason,
    },
};
use serde_json::{Value, json};
use sqlx::PgConnection;

/// Apply `work_wait_record` (`register`, `update`, `withdraw`, `release`) under the project fence.
pub async fn apply_wait_record(
    db: &mut PgConnection,
    work: &mut TriageWrite<'_>,
    args: &Value,
) -> CommandResult {
    let action = args["action"].as_str().ok_or_else(|| {
        Fault::Rule(
            "INVALID_INPUT",
            json!({"field": "action", "expected": ["register", "update", "withdraw", "release"]}),
        )
    })?;
    match action {
        "register" => register_wait(db, work, args).await,
        "update" => update_wait(db, work, args).await,
        "withdraw" => close_wait(db, work, args, "withdrawn").await,
        "release" => close_wait(db, work, args, "released").await,
        _ => Err(Fault::Rule(
            "INVALID_INPUT",
            json!({"field": "action", "expected": ["register", "update", "withdraw", "release"]}),
        )),
    }
}

async fn register_wait(
    db: &mut PgConnection,
    work: &mut TriageWrite<'_>,
    args: &Value,
) -> CommandResult {
    let (waiting_task, waiter_session, waiter_gen) = verify_waiter(db, work.project, args).await?;
    let target = verify_register_target(db, work.project, args, waiting_task).await?;
    let (reason, responsible, release_event) = parse_wait_metadata(db, work.project, args).await?;
    let waiter_kind = if waiter_session.is_some() { "session" } else { "ticket_handler" };
    let dkey = dedup_key(waiter_kind, waiting_task, waiter_session, target.kind, &target.id, release_event)?;
    check_duplicate_active(db, work.project, &target.id, &dkey, None).await?;
    let wait_id = new_id();
    let details = build_wait_details(
        (waiter_kind, waiting_task, waiter_session, waiter_gen),
        &target,
        (&reason, &responsible, release_event, &dkey),
        work,
    );
    insert_wait_rows(db, work, (&wait_id, waiting_task, waiter_session, &target.id), &details).await?;
    emit_wait_event(work, waiting_task, &target.id, "coordination_wait_registered", 1, &wait_id);
    load_wait_by_id(db, work.project, &wait_id).await?.ok_or_else(|| Fault::code("NOT_FOUND"))
}

async fn verify_waiter<'a>(
    db: &mut PgConnection,
    project: &str,
    args: &'a Value,
) -> Result<(Option<&'a str>, Option<&'a str>, Option<i64>), Fault> {
    let waiting_task = optional_id(args, "waiting_task_id")?;
    let waiter_session = optional_id(args, "waiter_session_id")?;
    if waiting_task.is_none() && waiter_session.is_none() {
        return Err(Fault::Rule("INVALID_INPUT", json!({"field": "waiting_task_id", "expected": "waiting_task_id or waiter_session_id"})));
    }
    if let Some(tid) = waiting_task { ensure_ticket_exists(db, project, tid, "waiting_task_id").await?; }
    let waiter_gen = match waiter_session {
        Some(sid) => Some(verified_project_session(db, project, sid, "waiter_session_id").await?),
        None => None,
    };
    Ok((waiting_task, waiter_session, waiter_gen))
}

async fn verify_register_target(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    waiting_task: Option<&str>,
) -> Result<TargetSpec, Fault> {
    let target = resolve_target(args, true)?.ok_or_else(|| Fault::Rule("INVALID_INPUT", json!({"field": "target_task_id"})))?;
    verify_target(db, project, target, waiting_task).await
}

async fn parse_wait_metadata(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
) -> Result<(String, Value, &'static str), Fault> {
    let reason = validate_reason(args.get("reason"), "reason")?;
    let responsible = parse_responsible_party(args.get("responsible_party"))?;
    verify_responsible_session(db, project, &responsible).await?;
    let release_event = parse_release_event(args.get("release_event"))?;
    Ok((reason, responsible, release_event))
}

fn build_wait_details(
    (waiter_kind, waiting_task, waiter_session, waiter_gen): (&str, Option<&str>, Option<&str>, Option<i64>),
    target: &TargetSpec,
    (reason, responsible, release_event, dkey): (&str, &Value, &str, &str),
    work: &TriageWrite<'_>,
) -> Value {
    let waiter = if waiter_kind == "session" {
        json!({"kind": "session", "session_id": waiter_session, "authorization_generation": waiter_gen, "task_id": waiting_task})
    } else {
        json!({"kind": "ticket_handler", "task_id": waiting_task})
    };
    let mut target_val = json!({"kind": target.kind, "id": target.id});
    if let Some(g) = target.generation {
        target_val["authorization_generation"] = json!(g);
    }
    json!({
        "wait_kind": "coordination_wait",
        "waiter": waiter,
        "target": target_val,
        "reason": reason,
        "responsible_party": responsible,
        "release_event": release_event,
        "dedup_key": dkey,
        "created_by_session_id": work.actor.issuer,
        "created_by_principal": work.actor.principal
    })
}

async fn insert_wait_rows(
    db: &mut PgConnection,
    work: &TriageWrite<'_>,
    (wait_id, waiting_task, waiter_session, target_id): (&str, Option<&str>, Option<&str>, &str),
    details: &Value,
) -> Result<(), Fault> {
    insert_workflow_row(db, work, (wait_id, waiting_task, COORDINATION_WAIT_FAMILY, target_id), details).await?;
    if let Some(sid) = waiter_session {
        let idx = session_index_id(wait_id);
        insert_workflow_row(db, work, (&idx, waiting_task, COORDINATION_WAIT_SESSION_FAMILY, sid), &json!({"wait_id": wait_id})).await?;
    }
    Ok(())
}

async fn insert_workflow_row(
    db: &mut PgConnection,
    work: &TriageWrite<'_>,
    (id, task_id, family, parent_id): (&str, Option<&str>, &str, &str),
    details: &Value,
) -> Result<(), Fault> {
    sqlx::query(
        "INSERT INTO checklist.workflow_records
         (id, project_id, task_id, family, revision, parent_id, state, actor, created_at, details)
         VALUES ($1,$2,$3,$4,1,$5,'active',$6,statement_timestamp(),$7)",
    )
    .bind(id).bind(work.project).bind(task_id).bind(family).bind(parent_id).bind(&work.actor.principal).bind(details)
    .execute(db)
    .await?;
    Ok(())
}

async fn load_active_wait<'a>(
    db: &mut PgConnection,
    project: &str,
    args: &'a Value,
) -> Result<(&'a str, Option<String>, Option<String>, Value), Fault> {
    let wait_id = require_wait_id(args)?;
    let (cur_rev, state, waiting_task, parent_id, details) =
        load_wait_for_update(db, project, wait_id).await?;
    revision(args, cur_rev)?;
    if state != "active" {
        return Err(Fault::Rule("INVALID_TRANSITION", json!({"state": state})));
    }
    Ok((wait_id, waiting_task, parent_id, details))
}

async fn update_wait(db: &mut PgConnection, work: &mut TriageWrite<'_>, args: &Value) -> CommandResult {
    let (wait_id, waiting_task, cur_parent, mut details) = load_active_wait(db, work.project, args).await?;
    let next_target_id = apply_wait_patch(db, work.project, (waiting_task.as_deref(), cur_parent, wait_id), args, &mut details).await?;
    let next_rev: i64 = sqlx::query_scalar(
        "UPDATE checklist.workflow_records SET revision=revision+1, parent_id=$3, details=$4
         WHERE project_id=$1 AND id=$2 AND family=$5 RETURNING revision::bigint",
    ).bind(work.project).bind(wait_id).bind(&next_target_id).bind(&details).bind(COORDINATION_WAIT_FAMILY)
    .fetch_one(&mut *db).await?;
    emit_wait_event(work, waiting_task.as_deref(), &next_target_id, "coordination_wait_updated", next_rev, wait_id);
    load_wait_by_id(db, work.project, wait_id).await?.ok_or_else(|| Fault::code("NOT_FOUND"))
}

async fn apply_wait_patch(
    db: &mut PgConnection,
    project: &str,
    (waiting_task, cur_parent, wait_id): (Option<&str>, Option<String>, &str),
    args: &Value,
    details: &mut Value,
) -> Result<String, Fault> {
    let (next_target_kind, next_target_id) = patch_target(db, project, (waiting_task, cur_parent), args, details).await?;
    let next_event = patch_fields(db, project, args, details).await?;
    let waiter_kind = details["waiter"]["kind"].as_str().unwrap_or("ticket_handler");
    let waiter_session = details["waiter"]["session_id"].as_str();
    let dkey = dedup_key(waiter_kind, waiting_task, waiter_session, next_target_kind, &next_target_id, next_event)?;
    check_duplicate_active(db, project, &next_target_id, &dkey, Some(wait_id)).await?;
    details["dedup_key"] = json!(dkey);
    Ok(next_target_id)
}

async fn patch_target(
    db: &mut PgConnection,
    project: &str,
    (waiting_task, cur_parent): (Option<&str>, Option<String>),
    args: &Value,
    details: &mut Value,
) -> Result<(&'static str, String), Fault> {
    let new_target = match resolve_target(args, false)? {
        Some(spec) => Some(verify_target(db, project, spec, waiting_task).await?),
        None => None,
    };
    let kind = new_target.as_ref().map(|t| t.kind).unwrap_or_else(|| match details["target"]["kind"].as_str() {
        Some("triage") => "triage",
        Some("session") => "session",
        _ => "ticket",
    });
    let id = new_target.as_ref().map(|t| t.id.clone()).or(cur_parent).ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    if let Some(t) = new_target {
        let mut tv = json!({"kind": t.kind, "id": t.id});
        if let Some(g) = t.generation { tv["authorization_generation"] = json!(g); }
        details["target"] = tv;
    }
    Ok((kind, id))
}

async fn patch_fields(db: &mut PgConnection, project: &str, args: &Value, details: &mut Value) -> Result<&'static str, Fault> {
    let next_event = parse_release_event(args.get("release_event").or_else(|| details.get("release_event")))?;
    if args.get("reason").is_some() {
        details["reason"] = json!(validate_reason(args.get("reason"), "reason")?);
    }
    if args.get("responsible_party").is_some() {
        let resp = parse_responsible_party(args.get("responsible_party"))?;
        verify_responsible_session(db, project, &resp).await?;
        details["responsible_party"] = resp;
    }
    details["release_event"] = json!(next_event);
    Ok(next_event)
}

async fn close_wait(
    db: &mut PgConnection,
    work: &mut TriageWrite<'_>,
    args: &Value,
    target_state: &'static str,
) -> CommandResult {
    let (wait_id, waiting_task, parent_id, mut details) = load_active_wait(db, work.project, args).await?;
    stamp_close_details(args, target_state, &work.actor.principal, &mut details)?;
    let next_rev = persist_close(db, work.project, wait_id, target_state, &details).await?;
    let event_kind = if target_state == "withdrawn" { "coordination_wait_withdrawn" } else { "coordination_wait_released" };
    emit_wait_event(work, waiting_task.as_deref(), parent_id.as_deref().unwrap_or(wait_id), event_kind, next_rev, wait_id);
    load_wait_by_id(db, work.project, wait_id).await?.ok_or_else(|| Fault::code("NOT_FOUND"))
}

fn stamp_close_details(args: &Value, target_state: &str, principal: &str, details: &mut Value) -> Result<(), Fault> {
    let reason = validate_reason(args.get("reason"), "reason")?;
    if target_state == "withdrawn" {
        details["withdrawn_reason"] = json!(reason);
        details["withdrawn_by"] = json!(principal);
    } else {
        details["release_reason"] = json!(reason);
        details["released_by"] = json!(principal);
        if let Some(ev) = args.get("released_by_event") {
            details["released_by_event"] = json!(parse_release_event(Some(ev))?);
        }
    }
    Ok(())
}

async fn persist_close(
    db: &mut PgConnection,
    project: &str,
    wait_id: &str,
    target_state: &str,
    details: &Value,
) -> Result<i64, Fault> {
    let next_rev: i64 = sqlx::query_scalar(
        "UPDATE checklist.workflow_records SET state=$3, revision=revision+1, details=$4
         WHERE project_id=$1 AND id=$2 AND family=$5 RETURNING revision::bigint",
    ).bind(project).bind(wait_id).bind(target_state).bind(details).bind(COORDINATION_WAIT_FAMILY)
    .fetch_one(&mut *db).await?;
    sqlx::query(
        "UPDATE checklist.workflow_records SET state=$3, revision=revision+1
         WHERE project_id=$1 AND id=$2 AND family=$4",
    ).bind(project).bind(session_index_id(wait_id)).bind(target_state).bind(COORDINATION_WAIT_SESSION_FAMILY)
    .execute(&mut *db).await?;
    Ok(next_rev)
}
