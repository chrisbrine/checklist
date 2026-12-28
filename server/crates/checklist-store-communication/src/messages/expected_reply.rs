//! Scoped expected-response tracking kept separate from delivery acknowledgment (CL-649).

mod auth;
use auth::{authorize_responder, is_original_sender, resolve_actor_role};

use super::{persist::Note, reply::Original};
use crate::write::Write;
pub(super) use checklist_domain::communication::expected_response::ExpectedReplyFrom;
use checklist_domain::communication::{
    Audience,
    expected_response::{apply_response_transition, initial_expectation, validate_reply_inputs},
    message_semantics::ExpectedResponseState,
};
use checklist_store_projects::{Fault, id};
use checklist_store_routing::routing;
use serde_json::{Value, json};
use sqlx::PgConnection;
use time::format_description::well_known::Rfc3339;

pub(super) fn validate_inputs(
    expects_reply: bool,
    from: Option<&ExpectedReplyFrom>,
    action: Option<&str>,
    reply_to: Option<&str>,
) -> Result<(), Fault> {
    validate_reply_inputs(expects_reply, from, action, reply_to)
        .map_err(|field| Fault::Rule("INVALID_INPUT", json!({"field": field})))?;
    if let Some(ExpectedReplyFrom::Session { session_id }) = from {
        id(&json!(session_id))?;
    }
    Ok(())
}

/// Prevent reply loops when replying to any message that already expects a reply.
pub(super) fn guard_reply_loop(expects_reply: bool, reply: Option<&Original>) -> Result<(), Fault> {
    if expects_reply
        && reply.is_some_and(|orig| {
            orig.details["reply_allowed"] == true || orig.details.get("expected_response").is_some()
        })
    {
        return Err(Fault::Rule(
            "FORBIDDEN",
            json!({"reason": "Cannot request another expected reply when answering an expected-response message."}),
        ));
    }
    Ok(())
}

/// True when the original note uses tracked expected responses (multi-recipient or role handoff).
pub(super) fn is_tracked_reply(
    reply: Option<&Original>,
    caller_session: Option<&str>,
    explicit: Option<&str>,
    action: Option<&str>,
) -> bool {
    let Some(orig) = reply else {
        return false;
    };
    let Some(expected) = orig.details.get("expected_response") else {
        return false;
    };
    if action.is_some() || expected["mode"] == "tracked" {
        return true;
    }
    if orig.details["reply_used"] == true {
        return false;
    }
    let role_handoff = expected["explicit_recipient"] != true
        && expected["responsible_role"].is_string()
        && orig.details["reply_recipient_session_id"].as_str() != caller_session;
    role_handoff
        || (orig.details["reply_allowed"] != true
            && (orig.task.is_some() || orig.triage.is_some())
            && explicit.is_none())
}

/// True if legacy single-use `reply_allowed` should be stamped alongside `expected_response`.
pub(super) fn should_stamp_single_use(
    work: &Write<'_>,
    explicit: Option<&str>,
    from: Option<&ExpectedReplyFrom>,
    route: &routing::Route,
    note: &Note<'_>,
) -> bool {
    if matches!(from, Some(ExpectedReplyFrom::Role { .. })) || route.targets.len() > 1 {
        return false;
    }
    explicit.is_some() || work.actor.proof.is_some() || (note.task.is_none() && note.triage.is_none())
}

/// Record structured `expected_response` state on a newly sent note with `expects_reply: true`.
pub(super) fn attach_expectation(
    work: &Write<'_>,
    explicit: Option<&str>,
    from: Option<&ExpectedReplyFrom>,
    route: &routing::Route,
    note: &mut Note<'_>,
) -> Result<(), Fault> {
    if let Some(ExpectedReplyFrom::Session { session_id }) = from
        && (!route.targets.contains_key(session_id)
            || work.actor.session.as_deref() == Some(session_id.as_str()))
    {
        return Err(Fault::Rule(
            "INVALID_INPUT",
            json!({"field": "expected_reply_from", "expected": "routed recipient session_id"}),
        ));
    }
    let single_use = should_stamp_single_use(work, explicit, from, route, note);
    let role = resolve_responsible_role(explicit, from, route, note);
    let recipients = build_recipient_entries(from, route);
    let now = now_rfc3339();
    note.details["expected_response"] = initial_expectation(
        (
            work.actor.session.as_deref().unwrap_or("human"),
            work.actor.kind,
        ),
        (
            if single_use { "single_use" } else { "tracked" },
            explicit.is_some(),
        ),
        role,
        recipients,
        &now,
    );
    Ok(())
}

fn resolve_responsible_role(
    explicit: Option<&str>,
    from: Option<&ExpectedReplyFrom>,
    route: &routing::Route,
    note: &Note<'_>,
) -> Option<String> {
    match from {
        Some(ExpectedReplyFrom::Role { role }) => Some(role.clone()),
        Some(ExpectedReplyFrom::Session { .. }) => None,
        None if explicit.is_some() => None,
        None if route.targets.len() > 1 => Some("all_recipients".into()),
        None => route
            .targets
            .values()
            .next()
            .map(|t| t.role.to_owned())
            .or_else(|| {
                note.task
                    .map(|_| "handler".into())
                    .or_else(|| note.triage.map(|_| "triage_orchestrator".into()))
            }),
    }
}

fn build_recipient_entries(from: Option<&ExpectedReplyFrom>, route: &routing::Route) -> Vec<Value> {
    let pending = ExpectedResponseState::Pending.wire();
    match from {
        Some(ExpectedReplyFrom::Session { session_id }) => {
            let role = route
                .targets
                .get(session_id)
                .map_or("recipient", |t| t.role);
            vec![json!({"session_id": session_id, "role": role, "state": pending})]
        }
        Some(ExpectedReplyFrom::Role { role }) if role != "all_recipients" => route
            .targets
            .values()
            .filter(|t| t.role == role.as_str())
            .map(|t| json!({"session_id": t.session, "role": t.role, "state": pending}))
            .collect(),
        _ => route
            .targets
            .values()
            .map(|t| json!({"session_id": t.session, "role": t.role, "state": pending}))
            .collect(),
    }
}

/// Build the route for a tracked reply or explicit resolve/withdraw action, verifying authorization.
pub(super) async fn tracked_reply_route(
    db: &mut PgConnection,
    work: &Write<'_>,
    original: &Original,
    explicit: Option<&str>,
    action: Option<&str>,
) -> Result<routing::Route, Fault> {
    let expected = original
        .details
        .get("expected_response")
        .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    authorize_responder(db, work, original, expected, action).await?;
    let mut route = routing::Route::default();
    if let Some(session) = explicit {
        let target = routing::recipient(db, work.project, session)
            .await?
            .ok_or_else(|| Fault::code("FORBIDDEN"))?;
        route.add(target.target("recipient", None));
        return Ok(route);
    }
    add_sender_target(db, work, expected, &mut route).await?;
    add_subject_handlers(db, work, original, &mut route).await?;
    Ok(route)
}

async fn add_sender_target(
    db: &mut PgConnection,
    work: &Write<'_>,
    expected: &Value,
    route: &mut routing::Route,
) -> Result<(), Fault> {
    let sender = expected["sender_session_id"]
        .as_str()
        .filter(|s| *s != "human" && work.actor.session.as_deref() != Some(*s));
    if let Some(sender) = sender
        && let Some(target) = routing::recipient(db, work.project, sender).await?
    {
        route.add(target.target("recipient", None));
    }
    Ok(())
}

async fn add_subject_handlers(
    db: &mut PgConnection,
    work: &Write<'_>,
    original: &Original,
    route: &mut routing::Route,
) -> Result<(), Fault> {
    if original.task.is_none() && original.triage.is_none() {
        return Ok(());
    }
    let scoped = routing::handlers(
        db,
        work.project,
        original.task.as_deref(),
        original.triage.as_deref().filter(|_| original.task.is_none()),
        Audience::All,
        work.actor.session.as_deref(),
    )
    .await?;
    for target in scoped.targets.into_values() {
        route.add(target);
    }
    Ok(())
}

/// Update ONLY the matching original message's `expected_response` after a reply, resolve, or withdraw.
pub(super) async fn update_original(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    original: &Original,
    reply_message_id: &str,
    action: Option<&str>,
    reason: &str,
) -> Result<(), Fault> {
    let Some(mut expected) = original.details.get("expected_response").cloned() else {
        return Ok(());
    };
    let now = now_rfc3339();
    let actor_session = work.actor.session.as_deref().unwrap_or("human");
    let actor_role = match work.actor.session.as_deref() {
        Some(session) => resolve_actor_role(db, work.project, original, session, &expected).await?,
        None => None,
    };
    let event_kind = apply_response_transition(
        &mut expected,
        is_original_sender(work, original),
        actor_role.as_deref(),
        (reply_message_id, actor_session, action, reason, &now),
    );
    let new_rev: i64 = sqlx::query_scalar(
        "UPDATE checklist.messages SET revision=revision+1,
            details=jsonb_set(details, '{expected_response}', $3::jsonb)
         WHERE project_id=$1 AND id=$2 RETURNING revision::bigint",
    )
    .bind(work.project)
    .bind(&original.id)
    .bind(&expected)
    .fetch_one(&mut *db)
    .await?;
    work.emit(
        &original.id,
        event_kind,
        "message",
        new_rev,
        json!({"reply_message_id": reply_message_id, "state": expected["state"]}),
    );
    Ok(())
}

fn now_rfc3339() -> String {
    time::OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_default()
}
