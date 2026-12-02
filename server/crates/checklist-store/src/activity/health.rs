use super::{ActivityRequest, AuthorizeActivity};
use crate::{
    Error, Store,
    admission::TransactionWork,
    base::Lane,
    communication::{ProtectedMessage, append_protected},
    events::{EventDraft, finish_transaction},
    identity::Subject,
    projects::{ReadError, ResourceView, lock_project_work, resource_etag},
};
use checklist_domain::{
    activity::{Advisory, Check, Settings, assess},
    communication::ProtectedNotice,
    identity::{Audience, identifier_valid},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HealthTarget {
    pub kind: String,
    pub id: String,
    pub phase: String,
    pub session_id: String,
    pub generation: i64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Progress {
    pub at: i64,
    pub clock: String,
    /// Identity of the last substantive checkpoint/submission.
    pub token: String,
}

pub struct HealthFacts {
    pub active_attention: bool,
    pub target: Option<HealthTarget>,
    pub progress: Option<Progress>,
    pub session_state: Option<String>,
    pub last_seen: Option<String>,
    pub known_waits: Vec<Value>,
    pub running_jobs: Vec<Value>,
}

pub trait HealthLookup: Send + Sync {
    /// Select the exact holder or active Triage orchestrator, accepted child
    /// progress and linked waits in this transaction. Check current policy
    /// and attempt/ancestry authorization when choosing a response target.
    fn facts(
        &self,
        db: &mut PgConnection,
        project: &str,
        task: &str,
    ) -> impl Future<Output = Result<HealthFacts, Error>> + Send;
}

#[derive(sqlx::FromRow)]
struct Ticket {
    revision: i64,
    category: String,
    acceptance: i64,
    manifest: Option<String>,
    created: Option<i64>,
    health: Option<Value>,
    settings: Option<Value>,
    settings_generation: Option<String>,
    settings_changed_at: Option<i64>,
}

impl Ticket {
    fn settings(&self) -> Result<Settings, Error> {
        self.settings
            .as_ref()
            .map(validate_settings)
            .transpose()
            .map(|settings| settings.unwrap_or_default())
            .map_err(|_| Error::Conflict)
    }

    fn eligible(&self, facts: &HealthFacts) -> bool {
        facts.active_attention
            && (!matches!(self.category.as_str(), "queued" | "parked" | "blocked")
                || facts
                    .target
                    .as_ref()
                    .is_some_and(|target| target.kind == "attempt"))
    }

    fn inactive_outcome(&self) -> &'static str {
        match self.category.as_str() {
            "queued" => "ticket_queued",
            "parked" => "ticket_parked",
            "blocked" => "ticket_blocked",
            _ => "ticket_inactive",
        }
    }

    fn state(&self) -> Result<State, Error> {
        self.health
            .clone()
            .map(serde_json::from_value)
            .transpose()
            .map(|state| state.unwrap_or_default())
            .map_err(|_| Error::Conflict)
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
struct State {
    target: Option<HealthTarget>,
    #[serde(default)]
    settings: Settings,
    settings_generation: Option<String>,
    acceptance: Option<i64>,
    manifest: Option<String>,
    observed: Option<i64>,
    baseline: i64,
    progress: Option<Progress>,
    open: Option<Open>,
    wait: Option<Wait>,
    #[serde(default)]
    wait_overdue: bool,
    response_without_new_progress: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct Open {
    id: String,
    deadline: i64,
    silence_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct Wait {
    reason: String,
    since: i64,
    request_id: String,
}

#[derive(Deserialize, Serialize)]
struct Request {
    target: Option<HealthTarget>,
    #[serde(default)]
    incarnation: Uuid,
    task_revision: i64,
    acceptance_revision: i64,
    manifest_id: Option<String>,
    requested_at: i64,
    last_progress: Option<Progress>,
    deadline: i64,
    outcome: Option<String>,
    #[serde(default)]
    response_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HealthAnswer {
    pub expected_revision: i64,
    pub request_id: String,
    pub progress: Option<String>,
    pub known_wait: Option<String>,
}

pub fn validate_settings(value: &Value) -> Result<Settings, Error> {
    let body = value
        .as_object()
        .filter(|body| body.len() == 3)
        .ok_or(Error::InvalidInput)?;
    let minutes = |key: &str| -> Result<u16, Error> {
        let number = body
            .get(key)
            .and_then(Value::as_f64)
            .filter(|n| n.fract() == 0.0 && (1.0..=10_080.0).contains(n))
            .ok_or(Error::InvalidInput)?;
        Ok(number as u16)
    };
    Ok(Settings {
        enabled: body
            .get("enabled")
            .and_then(Value::as_bool)
            .ok_or(Error::InvalidInput)?,
        inactivity_minutes: minutes("inactivity_minutes")?,
        response_grace_minutes: minutes("response_grace_minutes")?,
    })
}

async fn ticket(
    db: &mut PgConnection,
    project: &str,
    id: &str,
    write: bool,
) -> Result<Ticket, Error> {
    const BASE: &str = "SELECT t.revision::bigint, s.category,
           COALESCE((t.details->>'acceptance_revision')::bigint,1) AS acceptance,
           t.current_manifest_id::text AS manifest,
           floor(EXTRACT(EPOCH FROM t.created_at))::bigint AS created,
           t.details->'work_health' AS health,p.details->'work_health_settings' AS settings,
           p.details->>'work_health_generation' AS settings_generation,
           floor(EXTRACT(EPOCH FROM (p.details->>'work_health_changed_at')::timestamptz))::bigint
                AS settings_changed_at
        FROM checklist.tickets t
        JOIN checklist.projects p ON p.id=t.project_id AND NOT p.archived
        JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
        WHERE t.project_id=$1 AND t.id=$2 AND NOT t.purged AND NOT t.trashed AND NOT t.archived";
    if !identifier_valid(project) || !identifier_valid(id) {
        return Err(Error::InvalidInput);
    }
    let statement = if write {
        sqlx::AssertSqlSafe(format!("{BASE} FOR UPDATE OF t FOR SHARE OF p"))
    } else {
        sqlx::AssertSqlSafe(BASE.to_owned())
    };
    sqlx::query_as(statement)
        .bind(project)
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound)
}

async fn now(db: &mut PgConnection) -> Result<i64, Error> {
    Ok(
        sqlx::query_scalar("SELECT floor(EXTRACT(EPOCH FROM statement_timestamp()))::bigint")
            .fetch_one(db)
            .await?,
    )
}

fn time_value(value: i64) -> Value {
    OffsetDateTime::from_unix_timestamp(value)
        .ok()
        .and_then(|at| at.format(&Rfc3339).ok())
        .map_or(Value::Null, Value::String)
}

pub async fn health_get(
    store: &Store,
    auth: &impl AuthorizeActivity,
    lookup: &impl HealthLookup,
    project: &str,
    task: &str,
) -> Result<ResourceView, ReadError> {
    let (mut tx, installation) = store.begin(Lane::Snapshot).await?;
    let coverage = auth
        .authorize(
            &mut tx,
            ActivityRequest {
                method: "work_health_get",
                project: Some(project),
            },
        )
        .await?;
    coverage.check_subject(installation.authority_epoch)?;
    if !coverage.includes(project) || coverage.subject.audience() == Audience::Machine {
        return Err(Error::Unauthorized.into());
    }
    let ticket = ticket(&mut tx, project, task, false).await?;
    let facts = lookup.facts(&mut tx, project, task).await?;
    let data = view(&mut tx, project, &ticket, &facts).await?;
    let etag = resource_etag(
        &coverage.binding(store.identity()),
        "work_health_get",
        Some(project),
        &json!({"task_id":task}),
        &data,
        None,
    )?;
    tx.commit().await?;
    Ok(ResourceView { data, etag })
}

async fn view(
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
    let state = if !active {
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
    };
    let target = facts.target.as_ref().map(|target| json!({
        "kind":target.kind,"id":target.id,"phase":target.phase,"session_id":target.session_id,
        "generation":target.generation.to_string()
    })).unwrap_or_else(|| json!({
        "kind":"missing_handler","id":"missing","phase":"unknown","session_id":"","generation":""
    }));
    let mut waits = facts.known_waits.clone();
    if let Some(wait) = wait {
        waits.push(
            json!({"kind":"reported","reason":wait.reason,"since":time_value(wait.since),
                          "request_id":wait.request_id}),
        );
    }
    let interval = i64::from(settings.inactivity_minutes) * 60;
    let next = if active && settings.enabled && pending.is_none_or(|item| item.silence_id.is_none())
    {
        Some(pending.map(|item| item.deadline).unwrap_or_else(|| {
            let observed = saved.observed.filter(|_| current).map(|_| saved.baseline);
            baseline(ticket, facts, observed, current_time)
                .max(wait.map_or(i64::MIN, |w| w.since))
                .saturating_add(interval)
        }))
    } else {
        None
    };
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
        "reconciliation_needed":saved.observed.is_some() && !current
    });
    if let Some(next) = next {
        view["next_check_at"] = time_value(next);
    }
    if let Some(pending) = pending {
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
    }
    Ok(view)
}

fn baseline(ticket: &Ticket, facts: &HealthFacts, old: Option<i64>, now: i64) -> i64 {
    old.unwrap_or_else(|| {
        facts
            .progress
            .as_ref()
            .map(|p| p.at)
            .or(ticket.created)
            .unwrap_or(now)
    })
    .max(facts.progress.as_ref().map_or(i64::MIN, |p| p.at))
    .max(ticket.settings_changed_at.unwrap_or(i64::MIN))
    .min(now)
}

impl Store {
    /// One trusted observation. The 3I worker supplies bounded candidate
    /// selection. This method enqueues pickup records and emits no native job.
    pub async fn observe_activity_health(
        &self,
        lookup: &impl HealthLookup,
        project: &str,
        task: &str,
        observed_at: OffsetDateTime,
    ) -> Result<bool, ReadError> {
        let (mut tx, _) = self.begin(Lane::Write).await?;
        lock_project_work(&mut tx, project).await?;
        let selected = ticket(&mut tx, project, task, true).await?;
        let facts = lookup.facts(&mut tx, project, task).await?;
        let observation = Observation {
            project,
            task,
            at: observed_at.unix_timestamp(),
            incarnation: self.identity().incarnation,
        };
        let events = observe(&mut tx, observation, &selected, &facts).await?;
        let changed = !events.is_empty();
        finish_transaction(tx, events, false).await?;
        Ok(changed)
    }
}

#[derive(Clone, Copy)]
struct Observation<'a> {
    project: &'a str,
    task: &'a str,
    at: i64,
    incarnation: Uuid,
}

async fn observe(
    db: &mut PgConnection,
    input: Observation<'_>,
    ticket: &Ticket,
    facts: &HealthFacts,
) -> Result<Vec<EventDraft>, ReadError> {
    let Observation {
        project,
        task,
        at,
        incarnation,
    } = input;
    let mut state = ticket.state()?;
    let prior = state.clone();
    let settings = ticket.settings()?;
    let eligible = ticket.eligible(facts);
    if state.observed.is_none() && (!eligible || !settings.enabled) {
        return Ok(Vec::new());
    }
    let grace = i64::from(settings.response_grace_minutes) * 60;
    let mut events = Vec::new();
    let changed_target = prior.observed.is_some()
        && (state.target != facts.target
            || state.acceptance.is_some_and(|old| old != ticket.acceptance)
            || state.manifest != ticket.manifest);
    let settings_changed =
        state.settings_generation != ticket.settings_generation || state.settings != settings;
    let rebased = state.observed.is_some_and(|old| old > at);
    let advanced = facts.progress.as_ref().is_some_and(|p| {
        prior.observed.is_some()
            && prior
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
            close_request(db, input, &open.id, outcome, &mut events).await?;
        }
        if state.observed.is_some() {
            state.baseline = baseline(ticket, facts, None, at);
        }
        state.wait = None;
        state.wait_overdue = false;
        state.response_without_new_progress = false;
    }
    if state.observed.is_none() {
        state.baseline = baseline(ticket, facts, None, at);
    } else if settings_changed || rebased {
        state.baseline = at;
        if let Some(open) = &mut state.open
            && open.silence_id.is_none()
            && settings.enabled
        {
            open.deadline = at.saturating_add(grace);
            let mut request = read_request(db, project, task, &open.id).await?;
            request.deadline = open.deadline;
            write_request(db, project, &open.id, &request, &mut events).await?;
        }
    }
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
    let assessment = assess(settings, eligible, check(&state, ticket, facts, at), at);
    match assessment.advisory {
        Advisory::Request => {
            let deadline = at.saturating_add(grace);
            let request = Request {
                target: facts.target.clone(),
                incarnation,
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
                &mut events,
            )
            .await?;
            write_request(db, project, &id, &request, &mut events).await?;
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
                open.silence_id = Some(notice(db, project, task, &body, &mut events).await?);
            }
        }
        Advisory::ReportedWait => state.wait_overdue |= assessment.attention,
        _ => (),
    }
    if state != prior || prior.observed.is_none() {
        state.observed = Some(at);
        let due = assess(settings, eligible, check(&state, ticket, facts, at), at).next_check;
        save(
            db,
            project,
            task,
            prior.open.as_ref().map(|r| r.id.as_str()),
            &state,
            due,
            &mut events,
        )
        .await?;
    }
    Ok(events)
}

fn check(state: &State, ticket: &Ticket, facts: &HealthFacts, at: i64) -> Check {
    if let Some(open) = &state.open {
        Check::Requested {
            deadline: open.deadline,
            silence_recorded: open.silence_id.is_some(),
        }
    } else if let Some(wait) = &state.wait {
        Check::ReportedWait {
            since: wait.since.max(state.baseline),
        }
    } else {
        Check::Idle {
            since: baseline(ticket, facts, Some(state.baseline), at),
        }
    }
}

async fn notice(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    body: &str,
    events: &mut Vec<EventDraft>,
) -> Result<String, ReadError> {
    let work = append_protected(
        db,
        ProtectedMessage {
            project,
            task,
            body,
            kind: ProtectedNotice::WorkHealth,
        },
    )
    .await?;
    events.extend(work.events);
    Ok(work.outcome["id"]
        .as_str()
        .ok_or(Error::Conflict)?
        .to_owned())
}

async fn read_request(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    id: &str,
) -> Result<Request, Error> {
    let value: Value = sqlx::query_scalar(
        "SELECT details->'health_request' FROM checklist.messages WHERE project_id=$1 AND task_id=$2 AND id=$3
         AND author_kind='system' AND details ? 'health_request' FOR UPDATE",
    ).bind(project).bind(task).bind(id).fetch_optional(db).await?
        .ok_or(Error::NotFound)?;
    serde_json::from_value(value).map_err(|_| Error::Conflict)
}

async fn write_request(
    db: &mut PgConnection,
    project: &str,
    id: &str,
    request: &Request,
    events: &mut Vec<EventDraft>,
) -> Result<(), Error> {
    let revision: i64 = sqlx::query_scalar(
        "UPDATE checklist.messages SET details=details || jsonb_build_object('health_request',$3::jsonb),
             revision=revision+CASE WHEN details ? 'health_request' THEN 1 ELSE 0 END
         WHERE project_id=$1 AND id=$2 AND author_kind='system' RETURNING revision::bigint",
    ).bind(project).bind(id).bind(json!(request)).fetch_one(db).await?;
    if revision > 1 {
        events.push(EventDraft {
            id: Uuid::new_v4(),
            project_id: Some(project.into()),
            entity_id: Some(id.into()),
            actor: "system".into(),
            kind: "work_health_request_changed".into(),
            entity_kind: Some("message".into()),
            entity_revision: Some(revision),
            visibility: "project".into(),
            visibility_key: None,
            owner_proof_id: None,
            payload: json!({}),
        });
    }
    Ok(())
}

async fn close_request(
    db: &mut PgConnection,
    input: Observation<'_>,
    id: &str,
    outcome: &str,
    events: &mut Vec<EventDraft>,
) -> Result<(), ReadError> {
    let mut request = read_request(db, input.project, input.task, id).await?;
    if request.outcome.is_some() {
        return Ok(());
    }
    request.outcome = Some(outcome.into());
    record_outcome(db, input.project, input.task, id, &request, events).await?;
    Ok(())
}

async fn record_outcome(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    id: &str,
    request: &Request,
    events: &mut Vec<EventDraft>,
) -> Result<String, ReadError> {
    let outcome = request.outcome.as_deref().ok_or(Error::Conflict)?;
    write_request(db, project, id, request, events).await?;
    let body = format!("Work health check {id} ended with outcome {outcome}.");
    notice(db, project, task, &body, events).await
}

async fn save(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    previous_request: Option<&str>,
    state: &State,
    due: Option<i64>,
    events: &mut Vec<EventDraft>,
) -> Result<(), Error> {
    let revision: i64 = sqlx::query_scalar(
        "UPDATE checklist.tickets SET details=details || jsonb_build_object('work_health',$3::jsonb),
            health_due_at=to_timestamp($4::bigint::double precision),revision=revision+1
         WHERE project_id=$1 AND id=$2 RETURNING revision::bigint",
    ).bind(project).bind(task).bind(json!(state)).bind(due).fetch_one(db).await?;
    let message_id = state.open.as_ref().map(|open| open.id.as_str());
    let new_notice = if message_id != previous_request {
        message_id
    } else {
        state
            .open
            .as_ref()
            .and_then(|open| open.silence_id.as_deref())
    };
    events.push(EventDraft {
        id: Uuid::new_v4(),
        project_id: Some(project.into()),
        entity_id: Some(task.into()),
        actor: "system".into(),
        kind: "work_health_changed".into(),
        entity_kind: Some("task".into()),
        entity_revision: Some(revision),
        visibility: "project".into(),
        visibility_key: None,
        owner_proof_id: None,
        payload: new_notice.map_or_else(|| json!({}), |id| json!({"message_id":id})),
    });
    Ok(())
}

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
    respond(db, lookup, subject, project, task, answer, None).await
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
    respond(db, lookup, subject, project, task, &answer, Some(reply))
        .await
        .map(Some)
}

async fn respond(
    db: &mut PgConnection,
    lookup: &impl HealthLookup,
    subject: &Subject,
    project: &str,
    task: &str,
    answer: &HealthAnswer,
    existing_reply: Option<&str>,
) -> Result<TransactionWork<Value>, ReadError> {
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
        return Err(Error::InvalidInput.into());
    }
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
    if target.generation != subject.generation || current_generation != Some(target.generation) {
        return Err(ReadError::Rule("STALE_CLAIM", json!({})));
    }
    let (incarnation, at): (Uuid, i64) = sqlx::query_as(
        "SELECT incarnation,floor(EXTRACT(EPOCH FROM statement_timestamp()))::bigint FROM checklist.installation",
    ).fetch_one(&mut *db).await?;
    let open = state.open.as_ref().map(|open| open.id.as_str());
    let exact = request.incarnation == incarnation
        && request.target == facts.target
        && request.acceptance_revision == ticket.acceptance
        && request.manifest_id == ticket.manifest;
    if let Some(outcome) = &request.outcome {
        let outcome =
            if outcome == "resumed" && (!exact || open.is_some_and(|id| id != answer.request_id)) {
                "stale_request"
            } else {
                outcome
            };
        return Ok(TransactionWork::new(json!({
            "outcome":outcome,"request_id":answer.request_id,"replayed":true
        })));
    }
    // Ticket and request are locked. A reply can consume only the exact open slot.
    if request.incarnation != incarnation || open != Some(answer.request_id.as_str()) {
        return Ok(TransactionWork::new(json!({
            "outcome":"stale_request","request_id":answer.request_id,"replayed":true
        })));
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
    let mut events = Vec::new();
    let outcome_note =
        record_outcome(db, project, task, &answer.request_id, &request, &mut events).await?;
    events.push(EventDraft {
        id: Uuid::new_v4(), project_id: Some(project.into()), entity_id: Some(task.into()),
        actor: subject.principal.clone(), kind: "work_health_responded".into(),
        entity_kind: Some("task".into()), entity_revision: Some(ticket.revision),
        visibility: "project".into(), visibility_key: None, owner_proof_id: None,
        payload: json!({"message_id":outcome_note,"reply_id":response_id,"request_id":answer.request_id}),
    });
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
        assess(settings, true, check(&state, &ticket, &facts, at), at).next_check
    } else {
        state.wait = None;
        state.response_without_new_progress = false;
        (eligible && settings.enabled).then_some(at)
    };
    save(
        db,
        project,
        task,
        Some(&answer.request_id),
        &state,
        due,
        &mut events,
    )
    .await?;
    let mut work = TransactionWork::new(json!({
        "outcome":outcome,"request_id":answer.request_id,"response_id":response_id
    }));
    work.events = events;
    Ok(work)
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
    crate::base::lock_record_order(db).await?;
    sqlx::query(
        "INSERT INTO checklist.messages(project_id,id,revision,task_id,reply_to,author,
                  author_session_id,author_kind,origin,kind,effective_audience,body,created_at)
         VALUES($1,$2,1,$3,$4,$5,$6,'worker','agent','reply','all',$7,clock_timestamp())",
    )
    .bind(project)
    .bind(&id)
    .bind(task)
    .bind(&answer.request_id)
    .bind(&subject.principal)
    .bind(subject.issuer_id())
    .bind(body)
    .execute(db)
    .await?;
    Ok(id)
}
