mod observation;
mod projection;
mod reply;
pub use observation::observe_activity_health;
use projection::view;
pub use reply::{health_respond, reconcile_health_reply};

use super::ActivitySubject as Subject;
use super::{ActivityRequest, AuthorizeActivity};
use checklist_domain::{
    activity::{Advisory, Check, Settings, assess},
    communication::ProtectedNotice,
    identity::{Audience, identifier_valid},
};
use checklist_store_admission::TransactionWork;
use checklist_store_communication::messages::{ProtectedMessage, append_protected, health_outcome};
use checklist_store_core::{Error, Lane, Primary, lock_project_work};
use checklist_store_events::{EventDraft, finish_transaction};
use checklist_store_projects::{ReadError, ResourceView, resource_etag};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

pub use checklist_store_activity::health::{HealthFacts, HealthLookup, HealthTarget, Progress};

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
    primary: &Primary,
    auth: &impl AuthorizeActivity,
    lookup: &impl HealthLookup,
    project: &str,
    task: &str,
) -> Result<ResourceView, ReadError> {
    let (mut tx, installation) = primary.begin(Lane::Snapshot).await?;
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
        &coverage.binding(primary.identity()),
        "work_health_get",
        Some(project),
        &json!({"task_id":task}),
        &data,
        None,
    )?;
    tx.commit().await?;
    Ok(ResourceView { data, etag })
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
    record_outcome(db, (input.project, input.task), id, &request, None, events).await?;
    Ok(())
}

async fn record_outcome(
    db: &mut PgConnection,
    target: (&str, &str),
    id: &str,
    request: &Request,
    replier: Option<&str>,
    events: &mut Vec<EventDraft>,
) -> Result<String, ReadError> {
    let (project, task) = target;
    let outcome = request.outcome.as_deref().ok_or(Error::Conflict)?;
    write_request(db, project, id, request, events).await?;
    let body = format!("Work health check {id} ended with outcome {outcome}.");
    match replier {
        Some(replier) => {
            let work = health_outcome::append(db, project, task, &body, replier).await?;
            notice_id(work, events)
        }
        None => notice(db, project, task, &body, events).await,
    }
}

async fn save(
    db: &mut PgConnection,
    target: (&str, &str),
    previous_request: Option<&str>,
    state: &State,
    due: Option<i64>,
    events: &mut Vec<EventDraft>,
) -> Result<(), Error> {
    let (project, task) = target;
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

#[derive(Clone, Copy)]
struct Observation<'a> {
    project: &'a str,
    task: &'a str,
    at: i64,
    incarnation: Uuid,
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
    notice_id(work, events)
}

fn notice_id(
    work: TransactionWork<Value>,
    events: &mut Vec<EventDraft>,
) -> Result<String, ReadError> {
    events.extend(work.events);
    Ok(work.outcome["id"]
        .as_str()
        .ok_or(Error::Conflict)?
        .to_owned())
}
