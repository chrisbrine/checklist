mod lookup;
mod nonblocking;
mod observation;
mod projection;
mod reply;
mod saving;
mod ticket_sql;
pub use nonblocking::try_observe_activity_health;
pub use observation::observe_activity_health;
use projection::view;
pub use reply::{health_respond, reconcile_health_reply};
use saving::{save, save_check, set_due};

use super::{ActivityRequest, ActivitySubject as Subject, AuthorizeActivity};
use checklist_domain::{
    activity::{Advisory, assess},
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

pub use checklist_store_activity::health::{
    HealthAnswer, HealthFacts, HealthLookup, HealthNotes, HealthObservation, HealthTarget,
    Progress, validate_settings,
};
use checklist_store_activity::health_state::{
    Open, State, Ticket, Wait, baseline, check, note_is_due,
};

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

async fn ticket(
    db: &mut PgConnection,
    project: &str,
    id: &str,
    write: bool,
) -> Result<Ticket, Error> {
    if !identifier_valid(project) || !identifier_valid(id) {
        return Err(Error::InvalidInput);
    }
    sqlx::query_as(sqlx::AssertSqlSafe(ticket_sql::ticket_sql(write)))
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
    if !coverage.includes(project) || coverage.subject().audience() == Audience::Machine {
        return Err(Error::Unauthorized.into());
    }
    let (task_id, row) = lookup::resolve_and_load(&mut tx, project, task, false).await?;
    let facts = lookup.facts(&mut tx, project, &task_id).await?;
    let data = view(&mut tx, project, &row, &facts).await?;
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
    if input.notes == HealthNotes::Withheld {
        return Ok(write_request(db, input.project, id, &request, events).await?);
    }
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

#[derive(Clone, Copy)]
struct Observation<'a> {
    project: &'a str,
    task: &'a str,
    at: i64,
    incarnation: Uuid,
    notes: HealthNotes,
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
