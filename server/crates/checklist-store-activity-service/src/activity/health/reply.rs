use super::*;

/// Apply inside the ordinary authenticated agent command transaction, with
/// the already verified worker subject and the current store incarnation.
pub async fn health_respond(
    db: &mut PgConnection,
    lookup: &impl HealthLookup,
    subject: &Subject,
    project: &str,
    task: &str,
    answer: &HealthAnswer,
) -> Result<TransactionWork<Value>, ReadError> {
    respond(
        db,
        lookup,
        ReplyInput {
            subject,
            project,
            task,
            answer,
            existing_reply: None,
        },
    )
    .await
}

/// The communication command calls this after it saves a scoped worker
/// reply. The supplied reply must come from the same admitted transaction.
pub async fn reconcile_health_reply(
    db: &mut PgConnection,
    lookup: &impl HealthLookup,
    subject: &Subject,
    project: &str,
    task: &str,
    reply: &str,
) -> Result<Option<TransactionWork<Value>>, ReadError> {
    let correlated: Option<(String, i64)> = sqlx::query_as(
        "SELECT original.id::text,t.revision::bigint
         FROM checklist.messages m JOIN checklist.messages original
           ON original.project_id=m.project_id AND original.task_id=m.task_id AND original.id=m.reply_to
         JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id
         WHERE m.project_id=$1 AND m.task_id=$2 AND m.id=$3 AND m.author_session_id=$4
           AND m.author_kind='worker' AND original.author_kind='system'
           AND original.details ? 'health_request'",
    ).bind(project).bind(task).bind(reply).bind(subject.issuer_id()).fetch_optional(&mut *db).await?;
    let Some((request_id, expected_revision)) = correlated else {
        return Ok(None);
    };
    let answer = HealthAnswer {
        expected_revision,
        request_id,
        progress: None,
        known_wait: None,
    };
    respond(
        db,
        lookup,
        ReplyInput {
            subject,
            project,
            task,
            answer: &answer,
            existing_reply: Some(reply),
        },
    )
    .await
    .map(Some)
}

#[derive(Clone, Copy)]
struct ReplyInput<'a> {
    subject: &'a Subject,
    project: &'a str,
    task: &'a str,
    answer: &'a HealthAnswer,
    existing_reply: Option<&'a str>,
}
async fn respond(
    db: &mut PgConnection,
    lookup: &impl HealthLookup,
    input: ReplyInput<'_>,
) -> Result<TransactionWork<Value>, ReadError> {
    let ReplyInput {
        subject,
        project,
        task,
        answer,
        existing_reply,
    } = input;
    validate_reply(input)?;
    lock_project_work(db, project).await?;
    let ticket = ticket(db, project, task, true).await?;
    if ticket.revision != answer.expected_revision {
        return Err(ReadError::Rule(
            "REVISION_CONFLICT",
            json!({"revision":ticket.revision}),
        ));
    }
    let facts = lookup.facts(db, project, task).await?;
    let mut state = ticket.state()?;
    let mut request = read_request(db, project, task, &answer.request_id).await?;
    verify_recipient(db, subject, &request).await?;
    let (incarnation, at): (Uuid, i64) = sqlx::query_as(
        "SELECT incarnation,floor(EXTRACT(EPOCH FROM statement_timestamp()))::bigint FROM checklist.installation",
    ).fetch_one(&mut *db).await?;
    let exact = exact_request(&request, &ticket, &facts, incarnation);
    if let Some(work) = replay_outcome(&state, &request, answer, incarnation, exact) {
        return Ok(work);
    }
    let eligible = ticket.eligible(&facts);
    let resumed = exact && eligible;
    let outcome = if resumed {
        "resumed"
    } else {
        "fresh_claim_or_handoff_required"
    };
    let response_id = match existing_reply {
        Some(id) => id.to_owned(),
        None => save_reply(db, project, task, subject, answer).await?,
    };
    request.outcome = Some(outcome.into());
    request.response_id = Some(response_id.clone());
    let mut events = record_response(db, input, ticket.revision, &request, &response_id).await?;
    let due = apply_reply_state(&mut state, &ticket, &facts, input, at, resumed)?;
    save(
        db,
        (project, task),
        Some(&answer.request_id),
        &state,
        due,
        &mut events,
    )
    .await?;
    Ok(reply_work(
        outcome,
        &answer.request_id,
        &response_id,
        events,
    ))
}

async fn save_reply(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    subject: &Subject,
    answer: &HealthAnswer,
) -> Result<String, Error> {
    let id = Uuid::new_v4().to_string();
    let body = answer.progress.clone().unwrap_or_else(|| {
        format!(
            "Known wait: {}",
            answer.known_wait.as_deref().unwrap_or_default(),
        )
    });
    checklist_store_core::lock_record_order(db).await?;
    sqlx::query(
        "INSERT INTO checklist.messages(project_id,id,revision,task_id,reply_to,author,
                  author_session_id,author_kind,origin,kind,effective_audience,body,created_at)
         VALUES($1,$2,1,$3,$4,$5,$6,'worker','agent','reply','all',$7,clock_timestamp())",
    )
    .bind(project)
    .bind(&id)
    .bind(task)
    .bind(&answer.request_id)
    .bind(subject.principal())
    .bind(subject.issuer_id())
    .bind(body)
    .execute(db)
    .await?;
    Ok(id)
}

fn validate_reply(input: ReplyInput<'_>) -> Result<(), Error> {
    let ReplyInput {
        subject,
        answer,
        existing_reply,
        ..
    } = input;
    if subject.audience() != Audience::Agent
        || !identifier_valid(&answer.request_id)
        || existing_reply.is_none() && answer.progress.is_none() && answer.known_wait.is_none()
        || answer
            .known_wait
            .as_ref()
            .is_some_and(|s| s.trim().is_empty() || s.len() > 200)
        || answer
            .progress
            .as_ref()
            .is_some_and(|s| s.trim().is_empty() || s.len() > 16_384)
    {
        return Err(Error::InvalidInput);
    }
    Ok(())
}
async fn verify_recipient(
    db: &mut PgConnection,
    subject: &Subject,
    request: &Request,
) -> Result<(), ReadError> {
    let Some(target) = &request.target else {
        return Err(Error::Unauthorized.into());
    };
    if target.session_id != subject.issuer_id() {
        return Err(Error::Unauthorized.into());
    }
    let current_generation: Option<i64> = sqlx::query_scalar(
        "SELECT authorization_generation::bigint FROM checklist.sessions
         WHERE id=$1 AND state IN ('active','connected') AND ended_at IS NULL FOR SHARE",
    )
    .bind(&target.session_id)
    .fetch_optional(&mut *db)
    .await?;
    if target.generation != subject.generation() || current_generation != Some(target.generation) {
        return Err(ReadError::Rule("STALE_CLAIM", json!({})));
    }
    Ok(())
}
fn replay_outcome(
    state: &State,
    request: &Request,
    answer: &HealthAnswer,
    incarnation: Uuid,
    exact: bool,
) -> Option<TransactionWork<Value>> {
    let open = state.open.as_ref().map(|open| open.id.as_str());
    if let Some(outcome) = &request.outcome {
        let outcome =
            if outcome == "resumed" && (!exact || open.is_some_and(|id| id != answer.request_id)) {
                "stale_request"
            } else {
                outcome
            };
        return Some(TransactionWork::new(json!({
            "outcome":outcome,"request_id":answer.request_id,"replayed":true
        })));
    }
    // Ticket and request are locked. A reply can consume only the exact open slot.
    if request.incarnation != incarnation || open != Some(answer.request_id.as_str()) {
        return Some(TransactionWork::new(json!({
            "outcome":"stale_request","request_id":answer.request_id,"replayed":true
        })));
    }
    None
}
fn apply_reply_state(
    state: &mut State,
    ticket: &Ticket,
    facts: &HealthFacts,
    input: ReplyInput<'_>,
    at: i64,
    resumed: bool,
) -> Result<Option<i64>, Error> {
    let answer = input.answer;
    let eligible = ticket.eligible(facts);
    let settings = ticket.settings()?;
    state.open = None;
    state.wait_overdue = false;
    let due = if resumed {
        state.baseline = at;
        state.observed = Some(at);
        state.progress.clone_from(&facts.progress);
        state.response_without_new_progress = facts
            .progress
            .as_ref()
            .is_none_or(|p| at.saturating_sub(p.at) >= i64::from(settings.inactivity_minutes) * 60);
        state.wait = answer.known_wait.as_ref().map(|reason| Wait {
            reason: reason.trim().into(),
            since: at,
            request_id: answer.request_id.clone(),
        });
        assess(settings, true, check(state, ticket, facts, at), at).next_check
    } else {
        state.wait = None;
        state.response_without_new_progress = false;
        (eligible && settings.enabled).then_some(at)
    };
    Ok(due)
}

async fn record_response(
    db: &mut PgConnection,
    input: ReplyInput<'_>,
    revision: i64,
    request: &Request,
    response_id: &str,
) -> Result<Vec<EventDraft>, ReadError> {
    let ReplyInput {
        project,
        task,
        subject,
        answer,
        ..
    } = input;
    let mut events = Vec::new();
    let outcome_note = record_outcome(
        db,
        (project, task),
        &answer.request_id,
        request,
        Some(subject.issuer_id()),
        &mut events,
    )
    .await?;
    events.push(EventDraft {
        id: Uuid::new_v4(), project_id: Some(project.into()), entity_id: Some(task.into()),
        actor: subject.principal().to_owned(), kind: "work_health_responded".into(),
        entity_kind: Some("task".into()), entity_revision: Some(revision),
        visibility: "project".into(), visibility_key: None, owner_proof_id: None,
        payload: json!({"message_id":outcome_note,"reply_id":response_id,"request_id":answer.request_id}),
    });
    Ok(events)
}

fn reply_work(
    outcome: &str,
    request_id: &str,
    response_id: &str,
    events: Vec<EventDraft>,
) -> TransactionWork<Value> {
    let mut work = TransactionWork::new(json!({
        "outcome":outcome,"request_id":request_id,"response_id":response_id
    }));
    work.events = events;
    work
}

fn exact_request(
    request: &Request,
    ticket: &Ticket,
    facts: &HealthFacts,
    incarnation: Uuid,
) -> bool {
    request.incarnation == incarnation
        && request.target == facts.target
        && request.acceptance_revision == ticket.acceptance
        && request.manifest_id == ticket.manifest
}
