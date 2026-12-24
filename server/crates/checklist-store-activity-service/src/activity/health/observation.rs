use super::*;
use sqlx::{Postgres, Transaction};

/// One trusted observation. The 3I worker supplies bounded candidate
/// selection. This method enqueues pickup records and emits no native job.
pub async fn observe_activity_health(
    primary: &Primary,
    lookup: &impl HealthLookup,
    project: &str,
    task: &str,
    observed_at: OffsetDateTime,
    notes: HealthNotes,
) -> Result<bool, ReadError> {
    let (mut tx, _) = primary.begin(Lane::Write).await?;
    lock_project_work(&mut tx, project).await?;
    let selected = ticket(&mut tx, project, task, true).await?;
    let observation = Observation {
        project,
        task,
        at: observed_at.unix_timestamp(),
        incarnation: primary.identity().incarnation,
        notes,
    };
    run_observation(tx, lookup, observation, &selected).await
}

pub(super) async fn run_observation(
    mut tx: Transaction<'static, Postgres>,
    lookup: &impl HealthLookup,
    observation: Observation<'_>,
    selected: &Ticket,
) -> Result<bool, ReadError> {
    let facts = lookup
        .facts(&mut tx, observation.project, observation.task)
        .await?;
    let events = observe(&mut tx, observation, selected, &facts).await?;
    let changed = !events.is_empty();
    finish_transaction(tx, events, false).await?;
    Ok(changed)
}

async fn observe(
    db: &mut PgConnection,
    input: Observation<'_>,
    ticket: &Ticket,
    facts: &HealthFacts,
) -> Result<Vec<EventDraft>, ReadError> {
    let Observation { project, task, .. } = input;
    let mut state = ticket.state()?;
    let prior = state.clone();
    let settings = ticket.settings()?;
    let eligible = ticket.eligible(facts);
    if state.observed.is_none() && (!eligible || !settings.enabled) {
        // Nothing to check until the ticket or the settings change. That sets the time again.
        set_due(db, (project, task), None).await?;
        return Ok(Vec::new());
    }
    let mut events = Vec::new();
    reconcile_observation(db, input, ticket, facts, &mut state, &mut events).await?;
    state.target = facts.target.clone();
    state.settings = settings;
    state
        .settings_generation
        .clone_from(&ticket.settings_generation);
    state.acceptance = Some(ticket.acceptance);
    state.manifest.clone_from(&ticket.manifest);
    if settings.enabled {
        state.progress.clone_from(&facts.progress);
    }
    let due = assess_and_note(db, input, ticket, facts, &mut state, &mut events).await?;
    save_check(db, input, &prior, state, due, &mut events).await?;
    Ok(events)
}

/// Send the note that is due, or record that it is withheld. Returns the time of the next check.
async fn assess_and_note(
    db: &mut PgConnection,
    input: Observation<'_>,
    ticket: &Ticket,
    facts: &HealthFacts,
    state: &mut State,
    events: &mut Vec<EventDraft>,
) -> Result<Option<i64>, ReadError> {
    let (settings, eligible, at) = (ticket.settings()?, ticket.eligible(facts), input.at);
    let assessed = |state: &State| assess(settings, eligible, check(state, ticket, facts, at), at);
    state.withheld =
        input.notes == HealthNotes::Withheld && note_is_due(state, assessed(state).advisory);
    if state.withheld {
        // The time when a withheld note can go out is not known, so look again each interval.
        let interval = i64::from(settings.inactivity_minutes) * 60;
        return Ok(Some(at.saturating_add(interval)));
    }
    apply_assessment(db, input, ticket, facts, state, events).await?;
    Ok(assessed(state).next_check)
}

async fn reconcile_observation(
    db: &mut PgConnection,
    input: Observation<'_>,
    ticket: &Ticket,
    facts: &HealthFacts,
    state: &mut State,
    events: &mut Vec<EventDraft>,
) -> Result<(), ReadError> {
    let Observation {
        project, task, at, ..
    } = input;
    let settings = ticket.settings()?;
    let grace = i64::from(settings.response_grace_minutes) * 60;
    close_changed_observation(db, input, ticket, facts, state, events).await?;
    if state.observed.is_none() {
        state.baseline = baseline(ticket, facts, None, at);
    } else if state.settings_generation != ticket.settings_generation
        || state.settings != settings
        || state.observed.is_some_and(|old| old > at)
    {
        state.baseline = at;
        if let Some(open) = &mut state.open
            && open.silence_id.is_none()
            && settings.enabled
        {
            open.deadline = at.saturating_add(grace);
            let mut request = read_request(db, project, task, &open.id).await?;
            request.deadline = open.deadline;
            write_request(db, project, &open.id, &request, events).await?;
        }
    }
    Ok(())
}
async fn close_changed_observation(
    db: &mut PgConnection,
    input: Observation<'_>,
    ticket: &Ticket,
    facts: &HealthFacts,
    state: &mut State,
    events: &mut Vec<EventDraft>,
) -> Result<(), ReadError> {
    let at = input.at;
    let settings = ticket.settings()?;
    let eligible = ticket.eligible(facts);
    let changed_target = state.observed.is_some()
        && (state.target != facts.target
            || state.acceptance.is_some_and(|old| old != ticket.acceptance)
            || state.manifest != ticket.manifest);
    let advanced = facts.progress.as_ref().is_some_and(|p| {
        state.observed.is_some()
            && state
                .progress
                .as_ref()
                .is_none_or(|old| p.token != old.token || p.at > old.at)
    });
    if !eligible || changed_target || settings.enabled && advanced {
        if let Some(open) = state.open.take() {
            let outcome = if !eligible {
                ticket.inactive_outcome()
            } else if changed_target {
                "fresh_claim_or_handoff_required"
            } else {
                "progress_observed"
            };
            close_request(db, input, &open.id, outcome, events).await?;
        }
        if state.observed.is_some() {
            state.baseline = baseline(ticket, facts, None, at);
        }
        state.wait = None;
        state.wait_overdue = false;
        state.response_without_new_progress = false;
    }
    Ok(())
}
async fn apply_assessment(
    db: &mut PgConnection,
    input: Observation<'_>,
    ticket: &Ticket,
    facts: &HealthFacts,
    state: &mut State,
    events: &mut Vec<EventDraft>,
) -> Result<(), ReadError> {
    let Observation {
        project, task, at, ..
    } = input;
    let settings = ticket.settings()?;
    let eligible = ticket.eligible(facts);
    let grace = i64::from(settings.response_grace_minutes) * 60;
    let assessment = assess(settings, eligible, check(state, ticket, facts, at), at);
    match assessment.advisory {
        Advisory::Request => {
            let deadline = at.saturating_add(grace);
            let request = Request {
                target: facts.target.clone(),
                incarnation: input.incarnation,
                task_revision: ticket.revision,
                acceptance_revision: ticket.acceptance,
                manifest_id: ticket.manifest.clone(),
                requested_at: at,
                last_progress: facts.progress.clone(),
                deadline,
                outcome: None,
                response_id: None,
            };
            let id = notice(
                db,
                project,
                task,
                "Work health check. Reply with current progress or a known wait.",
                events,
            )
            .await?;
            write_request(db, project, &id, &request, events).await?;
            state.open = Some(Open {
                id,
                deadline,
                silence_id: None,
            });
        }
        Advisory::NoResponse => {
            let open = state.open.as_mut().ok_or(Error::Conflict)?;
            if open.silence_id.is_none() {
                let body = format!(
                    "No response to work health check {} by its deadline.",
                    open.id
                );
                open.silence_id = Some(notice(db, project, task, &body, events).await?);
            }
        }
        Advisory::ReportedWait => state.wait_overdue |= assessment.attention,
        _ => (),
    }
    Ok(())
}
