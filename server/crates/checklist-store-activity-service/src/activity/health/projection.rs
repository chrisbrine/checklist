use super::*;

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
    let target = target(facts);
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

fn note_withheld(saved: &State, active: bool, current: bool) -> bool {
    active && current && saved.withheld
}

fn state_name(
    saved: &State,
    facts: &HealthFacts,
    settings: Settings,
    active: bool,
    current: bool,
) -> &'static str {
    let pending = saved.open.as_ref().filter(|_| current);
    if !active {
        "inactive"
    } else if !settings.enabled {
        "paused"
    } else if let Some(pending) = pending {
        if pending.silence_id.is_some() {
            "no_response"
        } else {
            "awaiting_response"
        }
    } else if facts.target.is_none() {
        "missing_handler"
    } else if saved.observed.is_none() {
        "pending_check"
    } else {
        "current"
    }
}
fn target(facts: &HealthFacts) -> Value {
    facts.target.as_ref().map(|target| json!({
        "kind":target.kind,"id":target.id,"phase":target.phase,"session_id":target.session_id,
        "generation":target.generation.to_string()
    })).unwrap_or_else(|| json!({
        "kind":"missing_handler","id":"missing","phase":"unknown","session_id":"","generation":""
    }))
}
fn next_check(
    saved: &State,
    ticket: &Ticket,
    facts: &HealthFacts,
    settings: Settings,
    current: bool,
    current_time: i64,
) -> Option<i64> {
    let pending = saved.open.as_ref().filter(|_| current);
    let wait = saved.wait.as_ref().filter(|_| current);
    let active = ticket.eligible(facts);
    let interval = i64::from(settings.inactivity_minutes) * 60;
    let waiting = pending.is_none_or(|item| item.silence_id.is_none());
    if active && settings.enabled && waiting && !(current && saved.withheld) {
        Some(pending.map(|item| item.deadline).unwrap_or_else(|| {
            let observed = saved.observed.filter(|_| current).map(|_| saved.baseline);
            baseline(ticket, facts, observed, current_time)
                .max(wait.map_or(i64::MIN, |w| w.since))
                .saturating_add(interval)
        }))
    } else {
        None
    }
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
