use super::*;
use checklist_store_activity::health_state::{next_check, note_withheld, state_name, target_value};

pub(super) async fn view(
    db: &mut PgConnection,
    project: &str,
    ticket: &Ticket,
    facts: &HealthFacts,
) -> Result<Value, Error> {
    let saved = ticket.state()?;
    let settings = ticket.settings()?;
    let current_time = now(db).await?;
    let current = saved.target == facts.target
        && saved.acceptance.is_none_or(|old| old == ticket.acceptance)
        && saved.manifest == ticket.manifest;
    let active = ticket.eligible(facts);
    let pending = saved.open.as_ref().filter(|_| current);
    let wait = saved.wait.as_ref().filter(|_| current);
    let state = state_name(&saved, facts, settings, active, current);
    let target = target_value(facts);
    let mut waits = facts.known_waits.clone();
    if let Some(wait) = wait {
        waits.push(
            json!({"kind":"reported","reason":wait.reason,"since":time_value(wait.since),
                          "request_id":wait.request_id}),
        );
    }
    let next = next_check(&saved, ticket, facts, settings, current, current_time);
    let overdue_wait = wait.is_some() && saved.wait_overdue;
    let mut view = json!({
        "revision":ticket.revision,"state":state,"settings":settings,"current_target":target,
        "session_state":facts.session_state.as_deref().unwrap_or("unknown"),"last_seen":facts.last_seen,
        "last_progress_at":facts.progress.as_ref().map(|p| time_value(p.at)),
        "last_progress_clock":facts.progress.as_ref().map(|p| &p.clock),
        "known_waits":waits,"running_jobs":facts.running_jobs,"native_wake":"unavailable",
        "attention":active && settings.enabled && (state=="no_response" || state=="missing_handler"
            || state=="awaiting_response" && facts.target.is_none() || overdue_wait
            || current && saved.response_without_new_progress),
        "response_without_new_progress":current && saved.response_without_new_progress,
        "reported_wait_overdue":overdue_wait,
        "reconciliation_needed":saved.observed.is_some() && !current,
        "note_withheld":note_withheld(&saved, active, current)
    });
    if let Some(next) = next {
        view["next_check_at"] = time_value(next);
    }
    if let Some(pending) = pending {
        append_delivery(db, project, pending, &mut view).await?;
    }
    Ok(view)
}

async fn append_delivery(
    db: &mut PgConnection,
    project: &str,
    pending: &Open,
    view: &mut Value,
) -> Result<(), Error> {
    view["request_id"] = json!(pending.id);
    view["deadline"] = time_value(pending.deadline);
    view["no_response_note_id"] = json!(pending.silence_id);
    let deliveries: Vec<Value> = sqlx::query_scalar(
            "SELECT jsonb_build_object('id',id,'recipient_session_id',recipient_session_id,
                 'recipient_authorization_generation',recipient_generation::text,'state',state,
                 'push_state',push_state,'acknowledged_at',acknowledged_at)
             FROM checklist.deliveries WHERE project_id=$1 AND message_id=$2 ORDER BY storage_order LIMIT 32",
        ).bind(project).bind(&pending.id).fetch_all(db).await?;
    view["delivery_state"] = deliveries
        .first()
        .map(|d| d["state"].clone())
        .unwrap_or_else(|| json!("saved_for_pickup"));
    view["deliveries"] = json!(deliveries);
    Ok(())
}
