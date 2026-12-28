//! Authorization checks for expected-response replies, resolves, and withdrawals (CL-649).

use super::{Original, Write};
use checklist_domain::communication::Audience;
use checklist_store_projects::Fault;
use checklist_store_routing::routing;
use serde_json::Value;
use sqlx::PgConnection;

pub(super) async fn authorize_responder(
    db: &mut PgConnection,
    work: &Write<'_>,
    original: &Original,
    expected: &Value,
    action: Option<&str>,
) -> Result<(), Fault> {
    let is_sender = is_original_sender(work, original);
    if action == Some("withdraw") {
        return is_sender
            .then_some(())
            .ok_or_else(|| Fault::code("FORBIDDEN"));
    }
    if (is_sender && action == Some("resolve")) || work.actor.proof.is_some() {
        return Ok(());
    }
    let caller_session = work
        .actor
        .session
        .as_deref()
        .ok_or_else(|| Fault::code("FORBIDDEN"))?;
    if is_listed_recipient(expected, caller_session)
        || holds_responsible_role(db, work.project, original, expected, caller_session).await?
    {
        return Ok(());
    }
    Err(Fault::code("FORBIDDEN"))
}

pub(super) fn is_original_sender(work: &Write<'_>, original: &Original) -> bool {
    original.author == work.actor.principal && original.author_kind == work.actor.kind
}

fn is_listed_recipient(expected: &Value, caller_session: &str) -> bool {
    expected["recipients"]
        .as_array()
        .is_some_and(|list| list.iter().any(|r| r["session_id"] == caller_session))
}

pub(super) async fn resolve_actor_role(
    db: &mut PgConnection,
    project: &str,
    original: &Original,
    caller_session: &str,
    expected: &Value,
) -> Result<Option<String>, Fault> {
    if original.task.is_none() && original.triage.is_none() {
        return Ok(None);
    }
    let current = routing::handlers(
        db,
        project,
        original.task.as_deref(),
        original
            .triage
            .as_deref()
            .filter(|_| original.task.is_none()),
        Audience::All,
        None,
    )
    .await?;
    let primary = current.targets.get(caller_session).map(|t| t.role);
    let owes = |role| {
        checklist_domain::communication::expected_response::session_owes_reply(
            expected,
            caller_session,
            &[role],
        )
    };
    if current.orchestrator_session.as_deref() == Some(caller_session)
        && !primary.is_some_and(owes)
        && owes("triage_orchestrator")
    {
        return Ok(Some("triage_orchestrator".to_owned()));
    }
    Ok(primary.map(str::to_owned))
}

async fn holds_responsible_role(
    db: &mut PgConnection,
    project: &str,
    original: &Original,
    expected: &Value,
    caller_session: &str,
) -> Result<bool, Fault> {
    let Some(role) = expected["responsible_role"].as_str() else {
        return Ok(false);
    };
    let Some(actor_role) =
        resolve_actor_role(db, project, original, caller_session, expected).await?
    else {
        return Ok(false);
    };
    Ok(matches!(role, "all_recipients" | "recipient") || role == actor_role)
}
